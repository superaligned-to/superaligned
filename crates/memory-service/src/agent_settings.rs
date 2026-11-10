//! Generic per-agent recall and observe settings.

use memory_core::js_json::JsonValue;

use crate::config::schema::{issue, type_name};

/// The observe events a per-agent override may select, in the order the
/// TypeScript tuple names them.
pub const OBSERVE_EVENTS: [&str; 4] = [
    "context.resolve",
    "message.received",
    "tool.completed",
    "session.ended",
];

const LEGACY_EVENTS: [(&str, &[&str]); 4] = [
    ("session-start", &[]),
    (
        "user-prompt-recall",
        &["context.resolve", "message.received"],
    ),
    ("post-tool-observe", &["tool.completed"]),
    ("session-end", &["session.ended"]),
];

fn legacy(ev: &JsonValue) -> Option<&'static [&'static str]> {
    let name = ev.as_str()?;
    LEGACY_EVENTS
        .iter()
        .find(|(old, _)| *old == name)
        .map(|(_, new)| *new)
}

#[must_use]
pub fn migrate_observe_events(evs: &[JsonValue]) -> Vec<JsonValue> {
    let mut out: Vec<JsonValue> = Vec::new();
    for ev in evs {
        let mapped = match legacy(ev) {
            Some(names) => names
                .iter()
                .map(|n| JsonValue::String((*n).to_owned()))
                .collect(),
            None => vec![ev.clone()],
        };
        for x in mapped {
            if !out.contains(&x) {
                out.push(x);
            }
        }
    }
    out
}

const RENAMED_CONFIG_KEYS: [(&str, &str); 33] = [
    ("llmProvider", "llm_provider"),
    ("llmBaseUrl", "llm_base_url"),
    ("llmApiKey", "llm_api_key"),
    ("modelFast", "model_fast"),
    ("modelDeep", "model_deep"),
    ("bufferMaxTurns", "buffer_max_turns"),
    ("bufferMaxMinutes", "buffer_max_minutes"),
    ("extractionMinChars", "extraction_min_chars"),
    ("recallTokenBudget", "recall_token_budget"),
    ("recallMaxResults", "recall_max_results"),
    ("mmrLambda", "mmr_lambda"),
    ("graphEnabled", "graph_enabled"),
    ("graphMaxHops", "graph_max_hops"),
    ("graphBeamWidth", "graph_beam_width"),
    ("graphMinScore", "graph_min_score"),
    ("graphHopDecay", "graph_hop_decay"),
    ("semanticDedupThreshold", "semantic_dedup_threshold"),
    ("correctionConfidenceFloor", "correction_confidence_floor"),
    ("journalRetentionDays", "journal_retention_days"),
    ("journalMaxAgeDays", "journal_max_age_days"),
    ("alarmWindowHours", "alarm_window_hours"),
    ("alarmBaselineDays", "alarm_baseline_days"),
    ("alarmCooldownHours", "alarm_cooldown_hours"),
    ("alarmDuplicateShare", "alarm_duplicate_share"),
    ("signalWords", "signal_words"),
    ("extractionInstruction", "extraction_instruction"),
    ("judgeEnabled", "judge_enabled"),
    ("correctionsEnabled", "corrections_enabled"),
    ("neverStorePatterns", "never_store_patterns"),
    (
        "recallJournalRetentionDays",
        "recall_journal_retention_days",
    ),
    ("agentSilenceHours", "agent_silence_hours"),
    ("auditRetentionDays", "audit_retention_days"),
    ("agentOverrides", "agent_overrides"),
];

fn renamed_config_key(key: &str) -> Option<&'static str> {
    RENAMED_CONFIG_KEYS
        .iter()
        .find(|(old, _)| *old == key)
        .map(|(_, new)| *new)
}

/// The stored settings with every pre-ACLP `observeEvents` name mapped, or
/// `None` when nothing needed mapping.
#[must_use]
pub fn migrate_stored_settings(raw: &JsonValue) -> Option<JsonValue> {
    let first = migrate_stored_settings_once(raw)?;
    Some(migrate_stored_settings_once(&first).unwrap_or(first))
}

fn migrate_stored_settings_once(raw: &JsonValue) -> Option<JsonValue> {
    let JsonValue::Object(entries) = raw else {
        return None;
    };
    let mut changed = false;
    let kept: Vec<&(String, JsonValue)> = entries
        .iter()
        .filter(|(key, val)| {
            let stale = key == "extractionInstruction"
                && matches!(val, JsonValue::String(text) if text.contains("Return JSON only"));
            changed |= stale;
            !stale
        })
        .collect();
    let next: Vec<(String, JsonValue)> = kept
        .iter()
        .map(|(key, val)| {
            if let Some(snake) = renamed_config_key(key)
                && !kept.iter().any(|(k, _)| k == snake)
            {
                changed = true;
                return (snake.to_owned(), val.clone());
            }
            let (JsonValue::Object(overrides), "agent_overrides") = (val, key.as_str()) else {
                return (key.clone(), val.clone());
            };
            let migrated = overrides
                .iter()
                .map(|(id, layer)| {
                    let JsonValue::Object(fields) = layer else {
                        return (id.clone(), layer.clone());
                    };
                    let fields = fields
                        .iter()
                        .map(|(k, v)| match v {
                            JsonValue::Array(evs)
                                if k == "observeEvents"
                                    && evs.iter().any(|e| legacy(e).is_some()) =>
                            {
                                changed = true;
                                (k.clone(), JsonValue::Array(migrate_observe_events(evs)))
                            }
                            _ => (k.clone(), v.clone()),
                        })
                        .collect();
                    (id.clone(), JsonValue::Object(fields))
                })
                .collect();
            (key.clone(), JsonValue::Object(migrated))
        })
        .collect();
    changed.then_some(JsonValue::Object(next))
}

/// The recall parameter ranges: `(key, min, max, integer)`.
pub const RANGES: [(&str, f64, f64, bool); 7] = [
    ("budgetTokens", 32.0, 100000.0, true),
    ("limit", 1.0, 200.0, true),
    ("maxHops", 0.0, 12.0, true),
    ("beamWidth", 0.0, 512.0, true),
    ("minScore", 0.0, 1.0, false),
    ("hopDecay", 0.01, 1.0, false),
    ("mmrLambda", 0.0, 1.0, false),
];

/// The keys an agent override may carry, in schema order.
#[must_use]
pub fn setting_keys() -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = RANGES.iter().map(|(key, ..)| *key).collect();
    keys.push("observeEvents");
    keys
}

// Recall and observe settings do not contain namespace or tier policy.

fn number_bounds_issues(
    path: &mut Vec<String>,
    key: &str,
    value: &JsonValue,
    min: f64,
    max: f64,
    integer: bool,
    issues: &mut Vec<String>,
) {
    path.push(key.to_owned());
    match value {
        JsonValue::Number(number) => {
            // zod appends `.int()` after `.min().max()`, so the bounds report
            // first and the integrality check is last.
            if *number < min {
                issue(
                    issues,
                    path,
                    format!("Number must be greater than or equal to {min}"),
                );
            } else if *number > max {
                issue(
                    issues,
                    path,
                    format!("Number must be less than or equal to {max}"),
                );
            } else if integer && number.fract() != 0.0 {
                issue(issues, path, "Expected integer, received float");
            }
        }
        JsonValue::String(_)
        | JsonValue::Null
        | JsonValue::Bool(_)
        | JsonValue::Array(_)
        | JsonValue::Object(_) => issue(
            issues,
            path,
            format!("Expected number, received {}", type_name(value)),
        ),
    }
    path.pop();
}

/// One agent override (or a whole agent-settings object): every member
/// optional, unknown members refused, the numbers in their ranges.
pub fn validate_agent_override(
    path: &mut Vec<String>,
    value: &JsonValue,
    issues: &mut Vec<String>,
    _allow_scope: bool,
) {
    let JsonValue::Object(entries) = value else {
        issue(
            issues,
            path,
            format!("Expected object, received {}", type_name(value)),
        );
        return;
    };
    let keys = setting_keys();
    for (key, min, max, integer) in RANGES {
        if let Some((_, value)) = entries.iter().find(|(entry_key, _)| entry_key == key) {
            number_bounds_issues(path, key, value, min, max, integer, issues);
        }
    }
    if let Some((_, events)) = entries
        .iter()
        .find(|(entry_key, _)| entry_key == "observeEvents")
    {
        path.push("observeEvents".to_owned());
        match events {
            JsonValue::Array(items) => {
                if items.len() > OBSERVE_EVENTS.len() {
                    issue(
                        issues,
                        path,
                        format!(
                            "Array must contain at most {} element(s)",
                            OBSERVE_EVENTS.len()
                        ),
                    );
                }
                let mut seen: Vec<&str> = Vec::new();
                for (index, item) in items.iter().enumerate() {
                    path.push(index.to_string());
                    match item {
                        JsonValue::String(text) if OBSERVE_EVENTS.contains(&text.as_str()) => {
                            seen.push(text);
                        }
                        JsonValue::String(text) => {
                            let expected = OBSERVE_EVENTS
                                .iter()
                                .map(|event| format!("'{event}'"))
                                .collect::<Vec<_>>()
                                .join(" | ");
                            issue(
                                issues,
                                path,
                                format!(
                                    "Invalid enum value. Expected {expected}, received '{text}'"
                                ),
                            );
                        }
                        other => issue(
                            issues,
                            path,
                            format!(
                                "Expected {}, received {}",
                                enum_expectation(),
                                type_name(other)
                            ),
                        ),
                    }
                    path.pop();
                }
                if seen.len() == items.len() && seen.len() != unique(seen.clone()) {
                    issue(issues, path, "observeEvents must not repeat an event");
                }
            }
            other => issue(
                issues,
                path,
                format!("Expected array, received {}", type_name(other)),
            ),
        }
        path.pop();
    }
    let allowed = keys;
    let unknown: Vec<String> = entries
        .iter()
        .map(|(key, _)| key)
        .filter(|key| !allowed.contains(&key.as_str()))
        .map(|key| format!("'{key}'"))
        .collect();
    if !unknown.is_empty() {
        issue(
            issues,
            path,
            format!("Unrecognized key(s) in object: {}", unknown.join(", ")),
        );
    }
}

fn enum_expectation() -> String {
    OBSERVE_EVENTS
        .iter()
        .map(|event| format!("'{event}'"))
        .collect::<Vec<_>>()
        .join(" | ")
}

fn unique(mut values: Vec<&str>) -> usize {
    values.sort_unstable();
    values.dedup();
    values.len()
}

/// The whole per-agent settings map: each key identifies one capture agent.
pub fn validate_agent_overrides(
    path: &mut Vec<String>,
    value: &JsonValue,
    issues: &mut Vec<String>,
) {
    let JsonValue::Object(entries) = value else {
        issue(
            issues,
            path,
            format!("Expected object, received {}", type_name(value)),
        );
        return;
    };
    for (key, override_value) in entries {
        path.push(key.clone());
        validate_agent_override(path, override_value, issues, false);
        path.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issues_of(value: &str) -> Vec<String> {
        let parsed = match JsonValue::from_json_str(value) {
            Ok(parsed) => parsed,
            Err(error) => panic!("{value} is not JSON: {error}"),
        };
        let mut issues = Vec::new();
        let mut path = vec!["agent_overrides".to_owned()];
        validate_agent_overrides(&mut path, &parsed, &mut issues);
        issues
    }

    #[test]
    fn a_valid_map_has_no_issues() {
        assert!(
            issues_of(r#"{"google:abc":{"limit":10,"observeEvents":["session.ended"]}}"#)
                .is_empty()
        );
    }

    #[test]
    fn legacy_camel_case_config_keys_are_renamed_once() {
        let migrate = |raw: &str| {
            let parsed = JsonValue::from_json_str(raw).unwrap_or(JsonValue::Null);
            migrate_stored_settings(&parsed).map(|v| v.to_json_string())
        };
        assert_eq!(
            migrate(r#"{"modelFast":"a","mmrLambda":0.7}"#),
            Some(r#"{"model_fast":"a","mmr_lambda":0.7}"#.to_owned())
        );
        assert_eq!(migrate(r#"{"model_fast":"a"}"#), None);
        assert_eq!(
            migrate(r#"{"extractionInstruction":"x Return JSON only y","modelFast":"a"}"#),
            Some(r#"{"model_fast":"a"}"#.to_owned())
        );
        assert_eq!(
            migrate(r#"{"agentOverrides":{"g":{"observeEvents":["user-prompt-recall"]}}}"#),
            Some(r#"{"agent_overrides":{"g":{"observeEvents":["context.resolve","message.received"]}}}"#.to_owned())
        );
        assert_eq!(migrate(r#"{"modelFast":"old","model_fast":"new"}"#), None);
    }

    #[test]
    fn pre_aclp_events_map_onto_aclp_names() {
        let migrate = |raw: &str| {
            let parsed = JsonValue::from_json_str(raw).unwrap_or(JsonValue::Null);
            migrate_stored_settings(&parsed).map(|v| v.to_json_string())
        };
        assert_eq!(
            migrate(r#"{"agent_overrides":{"google:1":{"observeEvents":["user-prompt-recall"],"limit":4}}}"#),
            Some(
                r#"{"agent_overrides":{"google:1":{"observeEvents":["context.resolve","message.received"],"limit":4}}}"#
                    .to_owned()
            )
        );
        assert_eq!(
            migrate(r#"{"agent_overrides":{"a:1":{"observeEvents":["session-start","post-tool-observe","session-end"]}}}"#),
            Some(r#"{"agent_overrides":{"a:1":{"observeEvents":["tool.completed","session.ended"]}}}"#.to_owned())
        );
        assert_eq!(
            migrate(r#"{"agent_overrides":{"a:1":{"observeEvents":["context.resolve"]}}}"#),
            None
        );
        assert!(
            issues_of(r#"{"google:abc":{"observeEvents":["user-prompt-recall"]}}"#)
                .iter()
                .any(|issue| issue.starts_with("agent_overrides.google:abc.observeEvents.0:")),
            "a pre-ACLP name is refused on write"
        );
    }

    #[test]
    fn generic_override_limits_events_and_retired_policy_fields_are_rejected() {
        let issues = issues_of(r#"{"nope":{"scope":"wat","limit":0,"observeEvents":["x"]}}"#);
        assert!(
            issues
                .iter()
                .any(|issue| issue.starts_with("agent_overrides.nope.limit:"))
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.starts_with("agent_overrides.nope.observeEvents.0:"))
        );
        assert!(
            issues.iter().any(
                |issue| issue.starts_with("agent_overrides.nope:") && issue.contains("'scope'")
            )
        );
    }
}
