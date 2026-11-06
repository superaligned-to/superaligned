//! The alarm decision, and the durable half of it.
//!
//! Ported from `apps/server/src/ingest-alarm.ts` and
//! `ingest-alarm-state.ts`. The decision is a pure function of
//! an already-summarized window, the resolved thresholds and the last-fired
//! stamps, so the whole state machine is exercised from a fixture rather than
//! from a live corpus and a wall clock.
//!
//! Two branches carry the design. Zero
//! observations is *not* silence: with a non-empty baseline it is the
//! motivating incident, a hook that stopped arriving, and routing it to
//! silence as "operator idle" would have missed the outage this feature was
//! written for. Only an empty baseline alongside it is genuinely quiet — until
//! the baseline slides and the sweep empties it, which is what
//! `lastObservedAt` (read from state the sweep cannot reach) exists to answer.
//!
//! The duplicate-share comparison is inclusive on the silent side: a corpus
//! whose rejections are duplicate-dominated is saturated and behaving
//! correctly, and alarming on it is how an operator learns to mute the
//! channel.

use std::path::Path;

use memory_core::digest::ingest_summary::IngestSummary;
use memory_core::js_json::JsonValue;

use crate::log_scrub::scrub_text;
use crate::telegram::{
    ALARM_KINDS, Alarm, TelegramConfig, is_telegram_configured, merge_alarm_state,
    read_alarm_state, send_alarm,
};

/// The thresholds the evaluator reads, resolved from the settings store.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlarmThresholds {
    pub window_hours: f64,
    pub cooldown_hours: f64,
    /// 0-1. At or above it, a duplicate-dominated mix is healthy.
    pub duplicate_share: f64,
}

/// An absent or unreadable stamp has never fired, so it may fire now.
#[must_use]
pub fn cooldown_elapsed(last_fired_at: Option<&str>, at: &str, cooldown_hours: f64) -> bool {
    let Some(last_fired_at) = last_fired_at else {
        return true;
    };
    let (Some(last), Some(now)) = (
        memory_core::temporal::parse_instant(last_fired_at),
        memory_core::temporal::parse_instant(at),
    ) else {
        return true;
    };
    now - last >= cooldown_hours * 3_600_000.0
}

/// The kinds the window evaluator can raise; the rest have their own call
/// sites.
pub const EVALUATED_ALARM_KINDS: [&str; 3] = ["arrivals_stopped", "rejection_mix", "zero_yield"];

/// `detectAlarm`: the condition the window met, if any.
#[must_use]
pub fn detect_alarm(
    summary: &IngestSummary,
    duplicate_share_threshold: f64,
    ever_observed: bool,
) -> Option<String> {
    if summary.observations == 0.0 {
        return if summary.baseline_observations > 0.0 || ever_observed {
            Some("arrivals_stopped".to_owned())
        } else {
            None
        };
    }
    if summary.written > 0.0 {
        return None;
    }
    if summary.facts_produced == 0.0 {
        return Some("zero_yield".to_owned());
    }
    if summary.duplicate_share >= duplicate_share_threshold {
        None
    } else {
        Some("rejection_mix".to_owned())
    }
}

fn rejected_total(summary: &IngestSummary) -> f64 {
    summary.rejected.iter().map(|(_, count)| *count).sum()
}

fn reasons_of(summary: &IngestSummary) -> Vec<(String, f64)> {
    summary
        .rejected
        .iter()
        .filter(|(_, count)| *count > 0.0)
        .cloned()
        .collect()
}

fn metrics_of(kind: &str, summary: &IngestSummary) -> Vec<(String, f64)> {
    match kind {
        "arrivals_stopped" => vec![
            ("observations".to_owned(), 0.0),
            (
                "baselineObservations".to_owned(),
                summary.baseline_observations,
            ),
        ],
        "zero_yield" => vec![
            ("observations".to_owned(), summary.observations),
            ("facts".to_owned(), 0.0),
        ],
        _ => vec![
            ("observations".to_owned(), summary.observations),
            ("facts".to_owned(), summary.facts_produced),
            ("written".to_owned(), 0.0),
            ("rejected".to_owned(), rejected_total(summary)),
            ("duplicateShare".to_owned(), summary.duplicate_share),
        ],
    }
}

/// The decision: the condition, whether its cooldown blocked it, and the
/// alarm when it may be sent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlarmDecision {
    pub kind: Option<String>,
    pub suppressed: bool,
    pub alarm: Option<Alarm>,
}

/// The input: the window's summary, the thresholds, the stamps already read.
pub struct AlarmDecisionInput<'a> {
    pub summary: &'a IngestSummary,
    pub thresholds: AlarmThresholds,
    /// The last-fired stamp per kind, from the namespace's cooldown slot.
    pub last_fired_at: &'a AlarmCooldowns,
    pub at: String,
    pub namespace: Option<String>,
    /// Whether this namespace ever produced an observation, baseline aside.
    pub ever_observed: bool,
}

/// `evaluateAlarm`.
#[must_use]
pub fn evaluate_alarm(input: &AlarmDecisionInput<'_>) -> AlarmDecision {
    let Some(kind) = detect_alarm(
        input.summary,
        input.thresholds.duplicate_share,
        input.ever_observed,
    ) else {
        return AlarmDecision::default();
    };
    let last = input.last_fired_at.get("lastFiredAt", &kind);
    if !cooldown_elapsed(last, &input.at, input.thresholds.cooldown_hours) {
        return AlarmDecision {
            kind: Some(kind),
            suppressed: true,
            alarm: None,
        };
    }
    let mut alarm = Alarm {
        kind: kind.clone(),
        at: input.at.clone(),
        ..Alarm::default()
    };
    alarm.namespace = input.namespace.clone();
    alarm.window_hours = Some(input.thresholds.window_hours);
    alarm.metrics = Some(metrics_of(&kind, input.summary));
    if kind == "rejection_mix" {
        let reasons = reasons_of(input.summary);
        if !reasons.is_empty() {
            alarm.reasons = Some(reasons);
        }
    }
    AlarmDecision {
        kind: Some(kind),
        suppressed: false,
        alarm: Some(alarm),
    }
}

/// One namespace's cooldown slot, as ordered pairs (the file is an object).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlarmCooldowns {
    pub last_fired_at: Vec<(String, String)>,
    pub sent_counts: Vec<(String, f64)>,
    pub last_attempt_at: Vec<(String, String)>,
    pub last_error: Vec<(String, String)>,
}

impl AlarmCooldowns {
    /// One kind's value from one field.
    #[must_use]
    pub fn get(&self, field: &str, kind: &str) -> Option<&str> {
        match field {
            "lastFiredAt" => self
                .last_fired_at
                .iter()
                .find(|(key, _)| key == kind)
                .map(|(_, value)| value.as_str()),
            "lastAttemptAt" => self
                .last_attempt_at
                .iter()
                .find(|(key, _)| key == kind)
                .map(|(_, value)| value.as_str()),
            "lastError" => self
                .last_error
                .iter()
                .find(|(key, _)| key == kind)
                .map(|(_, value)| value.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn count(&self, kind: &str) -> Option<f64> {
        self.sent_counts
            .iter()
            .find(|(key, _)| key == kind)
            .map(|(_, value)| *value)
    }

    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("lastFiredAt".to_owned(), string_map(&self.last_fired_at)),
            ("sentCounts".to_owned(), number_map(&self.sent_counts)),
            (
                "lastAttemptAt".to_owned(),
                string_map(&self.last_attempt_at),
            ),
            // The cooldown slot's own field name (singular); the state file's
            // namespace projection reads them back from `lastErrors`.
            ("lastError".to_owned(), string_map(&self.last_error)),
        ])
    }
}

fn string_map(pairs: &[(String, String)]) -> JsonValue {
    JsonValue::Object(
        pairs
            .iter()
            .map(|(key, value)| (key.clone(), JsonValue::String(value.clone())))
            .collect(),
    )
}

fn number_map(pairs: &[(String, f64)]) -> JsonValue {
    JsonValue::Object(
        pairs
            .iter()
            .map(|(key, value)| (key.clone(), JsonValue::Number(*value)))
            .collect(),
    )
}

fn strings_of(value: Option<&JsonValue>) -> Vec<(String, String)> {
    match value {
        Some(JsonValue::Object(entries)) => entries
            .iter()
            .filter_map(|(key, value)| match value {
                JsonValue::String(text) if !text.is_empty() => Some((key.clone(), text.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn numbers_of(value: Option<&JsonValue>) -> Vec<(String, f64)> {
    match value {
        Some(JsonValue::Object(entries)) => entries
            .iter()
            .filter_map(|(key, value)| match value {
                JsonValue::Number(number) if number.is_finite() => Some((key.clone(), *number)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Only namespace slots. A flat legacy stamp is a scalar here, so it is
/// skipped.
fn by_namespace(value: Option<&JsonValue>) -> Vec<(String, JsonValue)> {
    match value {
        Some(JsonValue::Object(entries)) => entries
            .iter()
            .filter(|(_, slot)| matches!(slot, JsonValue::Object(_)))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// The namespace-shaped view of the whole state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NamespaceAlarmState {
    pub cooldowns: Vec<(String, AlarmCooldowns)>,
    pub last_observed_at: Vec<(String, String)>,
}

/// `namespaceAlarmStateOf`: the projection, without a second read.
#[must_use]
pub fn namespace_alarm_state_of(state: &JsonValue) -> NamespaceAlarmState {
    let field = |name: &str| -> Vec<(String, JsonValue)> {
        by_namespace(state.get(name))
            .into_iter()
            .map(|(namespace, slot)| {
                let kinds: Vec<(String, JsonValue)> = ALARM_KINDS
                    .iter()
                    .filter_map(|kind| {
                        slot.get(kind)
                            .map(|value| ((*kind).to_owned(), value.clone()))
                    })
                    .collect();
                (namespace, JsonValue::Object(kinds))
            })
            .collect()
    };
    let fired = field("lastFiredAt");
    let counts = field("sentCounts");
    let attempted = field("lastAttemptAt");
    let errors = field("lastErrors");
    let mut namespaces: Vec<String> = Vec::new();
    for source in [&fired, &counts, &attempted, &errors] {
        for (namespace, _) in source {
            if !namespaces.contains(namespace) {
                namespaces.push(namespace.clone());
            }
        }
    }
    let mut cooldowns = Vec::new();
    for namespace in namespaces {
        let slot = |source: &[(String, JsonValue)]| -> Option<JsonValue> {
            source
                .iter()
                .find(|(name, _)| name == &namespace)
                .map(|(_, value)| value.clone())
        };
        let entry = AlarmCooldowns {
            last_fired_at: strings_of(slot(&fired).as_ref()),
            sent_counts: numbers_of(slot(&counts).as_ref()),
            last_attempt_at: strings_of(slot(&attempted).as_ref()),
            last_error: strings_of(slot(&errors).as_ref()),
        };
        cooldowns.push((namespace, entry));
    }
    let last_observed_at = strings_of(state.get("lastObservedAt"));
    NamespaceAlarmState {
        cooldowns,
        last_observed_at,
    }
}

/// `readNamespaceAlarmState`.
pub async fn read_namespace_alarm_state(data_dir: &Path) -> NamespaceAlarmState {
    namespace_alarm_state_of(&read_alarm_state(data_dir).await)
}

/// `cooldownsFor`.
#[must_use]
pub fn cooldowns_for(state: &NamespaceAlarmState, namespace: &str) -> AlarmCooldowns {
    state
        .cooldowns
        .iter()
        .find(|(name, _)| name == namespace)
        .map(|(_, cooldowns)| cooldowns.clone())
        .unwrap_or_default()
}

/// The corpus-wide totals the overview's card reports, summed across
/// namespaces. A file left by the flat shape contributes its top-level stamps
/// here, so an upgrade does not blank the card it feeds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlarmTotals {
    pub last_fired_at: Vec<(String, String)>,
    pub sent_counts: Vec<(String, f64)>,
}

impl AlarmTotals {
    /// The wire view: the two maps as JSON objects.
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        JsonValue::Object(vec![
            ("lastFiredAt".to_owned(), string_map(&self.last_fired_at)),
            ("sentCounts".to_owned(), number_map(&self.sent_counts)),
        ])
    }
}

/// `readAlarmCooldowns`.
pub async fn read_alarm_cooldowns(data_dir: &Path) -> AlarmTotals {
    let state = read_alarm_state(data_dir).await;
    let mut totals = AlarmTotals {
        last_fired_at: strings_of(state.get("lastFiredAt")),
        sent_counts: numbers_of(state.get("sentCounts")),
    };
    for (_, slot) in by_namespace(state.get("lastFiredAt")) {
        for kind in ALARM_KINDS {
            let Some(at) = slot.get(kind).and_then(JsonValue::as_str) else {
                continue;
            };
            match totals
                .last_fired_at
                .iter_mut()
                .find(|(name, _)| name == kind)
            {
                Some(slot) => {
                    if at > slot.1.as_str() {
                        slot.1 = at.to_owned();
                    }
                }
                None => totals.last_fired_at.push((kind.to_owned(), at.to_owned())),
            }
        }
    }
    for (_, slot) in by_namespace(state.get("sentCounts")) {
        for kind in ALARM_KINDS {
            let Some(count) = slot.get(kind).and_then(JsonValue::as_f64) else {
                continue;
            };
            match totals.sent_counts.iter_mut().find(|(name, _)| name == kind) {
                Some(slot) => slot.1 += count,
                None => totals.sent_counts.push((kind.to_owned(), count)),
            }
        }
    }
    totals
}

/// An alarm with no namespace still needs a slot; a configured name is never
/// empty.
const UNSCOPED: &str = "";

fn namespace_of(alarm: &Alarm) -> String {
    alarm
        .namespace
        .clone()
        .unwrap_or_else(|| UNSCOPED.to_owned())
}

/// The whole field, rewritten with one namespace's slot replaced.
fn slotted_strings(
    state: &NamespaceAlarmState,
    field: &str,
    namespace: &str,
    slot: Vec<(String, String)>,
) -> JsonValue {
    let mut entries: Vec<(String, JsonValue)> = Vec::new();
    for (name, cooldowns) in &state.cooldowns {
        if name == namespace {
            continue;
        }
        let value = match field {
            "lastFiredAt" => string_map(&cooldowns.last_fired_at),
            "lastAttemptAt" => string_map(&cooldowns.last_attempt_at),
            _ => string_map(&cooldowns.last_error),
        };
        entries.push((name.clone(), value));
    }
    entries.push((namespace.to_owned(), string_map(&slot)));
    JsonValue::Object(entries)
}

fn slotted_numbers(
    state: &NamespaceAlarmState,
    namespace: &str,
    slot: Vec<(String, f64)>,
) -> JsonValue {
    let mut entries: Vec<(String, JsonValue)> = Vec::new();
    for (name, cooldowns) in &state.cooldowns {
        if name == namespace {
            continue;
        }
        entries.push((name.clone(), number_map(&cooldowns.sent_counts)));
    }
    entries.push((namespace.to_owned(), number_map(&slot)));
    JsonValue::Object(entries)
}

/// One read-modify-write for a send attempt: the per-kind attempt stamp
/// always, the fired-at stamp and the send count only when the channel took
/// the message, and the redacted error on failure. The patch is computed
/// inside `mergeAlarmState`'s lock from the state held there rather than from
/// a read taken before it.
async fn record_delivery(data_dir: &Path, namespace: &str, alarm: &Alarm, error: Option<&str>) {
    let kind = alarm.kind.clone();
    let at = alarm.at.clone();
    let error = error.map(str::to_owned);
    let namespace = namespace.to_owned();
    merge_alarm_state(data_dir, move |held| async move {
        let namespace = namespace.clone();
        let state = namespace_alarm_state_of(&held);
        let prev = cooldowns_for(&state, &namespace);
        let mut errors = prev.last_error.clone();
        errors.retain(|(name, _)| name != &kind);
        if let Some(error) = &error {
            errors.push((kind.clone(), error.clone()));
        }
        let mut last_errors: Vec<(String, JsonValue)> = Vec::new();
        for (name, cooldowns) in &state.cooldowns {
            if name == &namespace {
                continue;
            }
            last_errors.push((name.clone(), string_map(&cooldowns.last_error)));
        }
        last_errors.push((namespace.clone(), string_map(&errors)));
        let mut attempt = prev.last_attempt_at.clone();
        attempt.retain(|(name, _)| name != &kind);
        attempt.push((kind.clone(), at.clone()));
        let mut fired = prev.last_fired_at.clone();
        let mut counts = prev.sent_counts.clone();
        if error.is_none() {
            fired.retain(|(name, _)| name != &kind);
            fired.push((kind.clone(), at.clone()));
            match counts.iter_mut().find(|(name, _)| name == &kind) {
                Some(slot) => slot.1 += 1.0,
                None => counts.push((kind.clone(), 1.0)),
            }
        }
        JsonValue::Object(vec![
            (
                "lastAttemptAt".to_owned(),
                slotted_strings(&state, "lastAttemptAt", &namespace, attempt),
            ),
            ("lastErrors".to_owned(), JsonValue::Object(last_errors)),
            (
                "lastFiredAt".to_owned(),
                slotted_strings(&state, "lastFiredAt", &namespace, fired),
            ),
            (
                "sentCounts".to_owned(),
                slotted_numbers(&state, &namespace, counts),
            ),
        ])
    })
    .await;
}

/// `recordObservation`: remember that this namespace was ever alive, so a
/// window whose baseline has since been swept away is still read as an outage.
pub async fn record_observation(data_dir: &Path, namespace: &str, at: &str) {
    let state = read_namespace_alarm_state(data_dir).await;
    if let Some((_, held)) = state
        .last_observed_at
        .iter()
        .find(|(name, _)| name == namespace)
        && held.as_str() >= at
    {
        return;
    }
    let mut observed = state.last_observed_at.clone();
    match observed.iter_mut().find(|(name, _)| name == namespace) {
        Some(slot) => slot.1 = at.to_owned(),
        None => observed.push((namespace.to_owned(), at.to_owned())),
    }
    merge_alarm_state(data_dir, move |_held| async move {
        JsonValue::Object(vec![("lastObservedAt".to_owned(), string_map(&observed))])
    })
    .await;
}

/// `deliverAlarm`: send unless the kind fired in that namespace within the
/// cooldown, record the attempt either way, and count it only if the channel
/// took it. Never throws — an alarm that cannot be sent must not become the
/// failure it was describing.
pub async fn deliver_alarm(
    client: &reqwest::Client,
    config: &TelegramConfig,
    alarm: &Alarm,
    cooldown_hours: f64,
) -> bool {
    if !is_telegram_configured(config) {
        return false;
    }
    let namespace = namespace_of(alarm);
    let state = read_namespace_alarm_state(&config.data_dir).await;
    let cooldowns = cooldowns_for(&state, &namespace);
    if !cooldown_elapsed(
        cooldowns.get("lastFiredAt", &alarm.kind),
        &alarm.at,
        cooldown_hours,
    ) {
        return false;
    }
    if send_alarm(client, config, alarm).await {
        record_delivery(&config.data_dir, &namespace, alarm, None).await;
        return true;
    }
    let error = last_send_error(config).await;
    record_delivery(&config.data_dir, &namespace, alarm, Some(&error)).await;
    false
}

/// The failure text `sendAlarm` stamps into its own `lastError`, read back
/// rather than widening the sender's return contract. Redacted again here:
/// this is the last boundary before the text becomes durable alarm state.
async fn last_send_error(config: &TelegramConfig) -> String {
    let state = read_alarm_state(&config.data_dir).await;
    if let Some(text) = state.get("lastError").and_then(JsonValue::as_str) {
        let token = config.telegram_bot_token.as_deref().unwrap_or("");
        return crate::telegram::redact_token(&scrub_text(text), token);
    }
    "Telegram sendMessage failed".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(overrides: impl FnOnce(&mut IngestSummary)) -> IngestSummary {
        let mut summary = IngestSummary {
            observations: 10.0,
            buffer_verdicts: Vec::new(),
            extractions: 3.0,
            facts_produced: 3.0,
            stage_errors: 0.0,
            written: 2.0,
            rejected: vec![("duplicate".to_owned(), 3.0), ("judge".to_owned(), 1.0)],
            last_write_at: None,
            yield_pct: 0.0,
            duplicate_share: 0.6,
            dropped_appends: 0.0,
            baseline_observations: 10.0,
            written_per_day: Vec::new(),
            observed_per_day: Vec::new(),
        };
        overrides(&mut summary);
        summary
    }

    fn thresholds() -> AlarmThresholds {
        AlarmThresholds {
            window_hours: 24.0,
            cooldown_hours: 24.0,
            duplicate_share: 0.8,
        }
    }

    #[test]
    fn the_decision_branches_match_the_recorded_cases() {
        assert_eq!(detect_alarm(&summary(|_| {}), 0.8, false), None);
        assert_eq!(
            detect_alarm(&summary(|s| s.observations = 0.0), 0.8, false),
            Some("arrivals_stopped".to_owned())
        );
        assert_eq!(
            detect_alarm(
                &summary(|s| {
                    s.observations = 0.0;
                    s.baseline_observations = 0.0;
                }),
                0.8,
                false
            ),
            None
        );
        assert_eq!(
            detect_alarm(
                &summary(|s| {
                    s.observations = 0.0;
                    s.baseline_observations = 0.0;
                }),
                0.8,
                true
            ),
            Some("arrivals_stopped".to_owned())
        );
        assert_eq!(
            detect_alarm(
                &summary(|s| {
                    s.written = 0.0;
                    s.facts_produced = 0.0;
                }),
                0.8,
                false
            ),
            Some("zero_yield".to_owned())
        );
        assert_eq!(
            detect_alarm(
                &summary(|s| {
                    s.written = 0.0;
                    s.duplicate_share = 0.1;
                }),
                0.8,
                false
            ),
            Some("rejection_mix".to_owned())
        );
        assert_eq!(
            detect_alarm(
                &summary(|s| {
                    s.written = 0.0;
                    s.duplicate_share = 0.8;
                }),
                0.8,
                false
            ),
            None,
            "a duplicate-dominated corpus is healthy"
        );
    }

    #[test]
    fn the_evaluator_names_its_condition_and_suppresses_on_cooldown() {
        let summary = summary(|s| s.observations = 0.0);
        let decision = evaluate_alarm(&AlarmDecisionInput {
            summary: &summary,
            thresholds: thresholds(),
            last_fired_at: &AlarmCooldowns::default(),
            at: "2026-03-01T10:00:00.000Z".to_owned(),
            namespace: Some("main".to_owned()),
            ever_observed: false,
        });
        assert_eq!(decision.kind.as_deref(), Some("arrivals_stopped"));
        assert!(!decision.suppressed);
        let alarm = decision.alarm.unwrap_or_default();
        assert_eq!(
            alarm.metrics,
            Some(vec![
                ("observations".to_owned(), 0.0),
                ("baselineObservations".to_owned(), 10.0)
            ])
        );

        let recent = AlarmCooldowns {
            last_fired_at: vec![(
                "arrivals_stopped".to_owned(),
                "2026-03-01T09:59:59.000Z".to_owned(),
            )],
            ..AlarmCooldowns::default()
        };
        let decision = evaluate_alarm(&AlarmDecisionInput {
            summary: &summary,
            thresholds: thresholds(),
            last_fired_at: &recent,
            at: "2026-03-01T10:00:00.000Z".to_owned(),
            namespace: None,
            ever_observed: false,
        });
        assert!(decision.suppressed);
        assert!(decision.alarm.is_none());
    }

    #[test]
    fn cooldowns_compare_against_the_recorded_stamps() {
        let at = "2026-03-01T10:00:00.000Z";
        assert!(cooldown_elapsed(None, at, 24.0));
        assert!(!cooldown_elapsed(
            Some("2026-03-01T09:59:59.000Z"),
            at,
            24.0
        ));
        assert!(cooldown_elapsed(Some("2026-02-28T10:00:00.000Z"), at, 24.0));
        assert!(cooldown_elapsed(Some("not a date"), at, 24.0));
    }

    #[tokio::test]
    async fn observations_and_cooldown_totals_round_trip() {
        let dir = std::env::temp_dir().join(format!("memory-alarm-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("{error}"));
        record_observation(&dir, "main", "2026-03-01T10:00:00.000Z").await;
        record_observation(&dir, "main", "2026-03-01T09:00:00.000Z").await;
        record_observation(&dir, "other", "2026-03-01T10:00:01.000Z").await;
        let state = read_namespace_alarm_state(&dir).await;
        assert_eq!(
            state.last_observed_at,
            vec![
                ("main".to_owned(), "2026-03-01T10:00:00.000Z".to_owned()),
                ("other".to_owned(), "2026-03-01T10:00:01.000Z".to_owned())
            ],
            "the stamp only advances"
        );
        assert!(cooldowns_for(&state, "main").last_fired_at.is_empty());
        assert_eq!(read_alarm_cooldowns(&dir).await, AlarmTotals::default());
    }
}
