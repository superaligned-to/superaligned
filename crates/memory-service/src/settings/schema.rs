//! The editable key space and settings-store validation.

use memory_core::js_json::JsonValue;

use crate::config::schema::field_of;
use crate::config::validate::{path_label, validate};

pub use crate::config::schema::{
    EXTRACTION_INSTRUCTION_MAX, NEVER_STORE_MAX, NEVER_STORE_PATTERN_MAX, READ_ONLY_KEYS,
    SECRET_KEYS, WRITABLE_SECRET_KEYS, editable_keys,
};

pub const AUDIT_TAIL: usize = 50;

/// A store value: `SettingsError` message shape, message-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError {
    message: String,
}

impl SettingsError {
    #[must_use]
    pub fn message(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SettingsError {}

impl From<crate::config::ConfigError> for SettingsError {
    fn from(error: crate::config::ConfigError) -> Self {
        SettingsError::message(error.text())
    }
}

fn joined(issues: &[String]) -> SettingsError {
    SettingsError::message(issues.join("; "))
}

/// The parsed size of a settings object: the keys that were set.
pub type StoreEntries = Vec<(String, JsonValue)>;

/// `parsePatch`: the object check, the registry refusals, then zod's schema
/// over the whole patch — issues in schema order, unknown keys last.
pub fn parse_patch(patch: &JsonValue) -> Result<StoreEntries, SettingsError> {
    let JsonValue::Object(entries) = patch else {
        return Err(SettingsError::message("settings must be a JSON object"));
    };
    refuse_uneditable(entries)?;
    match validate_entries(entries) {
        Ok(parsed) => Ok(parsed),
        Err(issues) => Err(joined(&issues)),
    }
}

/// The schema over an object of settings keys: every member validated, the
/// unknown keys refused, and the result in schema order with the transforms
/// applied (the trimmed strings zod would hand back). Shared by the patch
/// path and the file path, which differ only in the refusal pre-checks and the
/// wrapper around the issue list.
pub(crate) fn validate_entries(
    entries: &[(String, JsonValue)],
) -> Result<StoreEntries, Vec<String>> {
    let mut issues: Vec<String> = Vec::new();
    let mut parsed: Vec<(String, JsonValue)> = Vec::new();
    for key in editable_keys() {
        let Some((_, value)) = entries.iter().find(|(entry_key, _)| entry_key == key) else {
            continue;
        };
        let Some(field) = field_of(key) else {
            continue;
        };
        let mut path = vec![key.to_owned()];
        match validate(&mut path, field.settings_validator(), value, &mut issues) {
            Some(validated) if field.scope.in_config() => {
                parsed.push((key.to_owned(), validated));
            }
            Some(_) => parsed.push((key.to_owned(), normalize_store_only(key, value))),
            None => {}
        }
    }
    let unknown: Vec<String> = entries
        .iter()
        .map(|(key, _)| key)
        .filter(|key| !editable_keys().contains(&key.as_str()))
        .map(|key| format!("'{key}'"))
        .collect();
    if !unknown.is_empty() {
        issues.push(format!(
            "{}: Unrecognized key(s) in object: {}",
            path_label(&[]),
            unknown.join(", ")
        ));
    }
    if issues.is_empty() {
        Ok(parsed)
    } else {
        Err(issues)
    }
}

/// The transforms zod applies after the checks, and the *shape* of the parsed
/// value: a nested object comes back in the order its schema declares, not in
/// the order the patch wrote it — `janitorSchedule` is always `enabled`,
/// `cron`, `daysOfWeek`, `windowMinutes`, `namespaces`, `timeOfDay`, whatever
/// order the caller used. The stored bytes depend on it.
fn normalize_store_only(key: &str, value: &JsonValue) -> JsonValue {
    fn entries_of(value: &JsonValue) -> &[(String, JsonValue)] {
        value.as_object().unwrap_or(&[])
    }
    fn text_of(entries: &[(String, JsonValue)], key: &str) -> Option<String> {
        entries
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .and_then(|(_, value)| value.as_str())
            .map(|text| text.trim().to_owned())
    }
    fn number_or_bool(entries: &[(String, JsonValue)], key: &str) -> Option<JsonValue> {
        entries
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, value)| value.clone())
    }
    match key {
        "extractionInstruction" => match value {
            JsonValue::String(text) => JsonValue::String(text.trim().to_owned()),
            other => other.clone(),
        },
        "signalWords" => {
            let entries = entries_of(value);
            JsonValue::Object(
                crate::signal::LEVELS
                    .iter()
                    .map(|level| {
                        let list = entries
                            .iter()
                            .find(|(entry_key, _)| entry_key == level)
                            .and_then(|(_, list)| list.as_array())
                            .map(|items| {
                                items
                                    .iter()
                                    .map(|item| match item {
                                        JsonValue::String(word) => {
                                            JsonValue::String(word.trim().to_owned())
                                        }
                                        other => other.clone(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        ((*level).to_owned(), JsonValue::Array(list))
                    })
                    .collect(),
            )
        }
        "janitorSchedule" => {
            let entries = entries_of(value);
            let mut out: Vec<(String, JsonValue)> = Vec::new();
            for key in [
                "enabled",
                "cron",
                "daysOfWeek",
                "windowMinutes",
                "namespaces",
                "timeOfDay",
            ] {
                match key {
                    "cron" => {
                        if let Some(text) = text_of(entries, key) {
                            out.push((key.to_owned(), JsonValue::String(text)));
                        }
                    }
                    _ => {
                        if let Some(found) = number_or_bool(entries, key) {
                            out.push((key.to_owned(), found));
                        }
                    }
                }
            }
            JsonValue::Object(out)
        }
        "agentOverrides" => {
            let entries = entries_of(value);
            JsonValue::Object(
                entries
                    .iter()
                    .map(|(id, override_value)| {
                        let override_entries = entries_of(override_value);
                        let mut out: Vec<(String, JsonValue)> = Vec::new();
                        for (setting, ..) in crate::agent_settings::RANGES {
                            if let Some(found) = number_or_bool(override_entries, setting) {
                                out.push((setting.to_owned(), found));
                            }
                        }
                        if let Some(found) = number_or_bool(override_entries, "observeEvents") {
                            out.push(("observeEvents".to_owned(), found));
                        }
                        (id.clone(), JsonValue::Object(out))
                    })
                    .collect(),
            )
        }
        _ => value.clone(),
    }
}

fn refuse_uneditable(entries: &[(String, JsonValue)]) -> Result<(), SettingsError> {
    for (key, _) in entries {
        if SECRET_KEYS.contains(&key.as_str()) && !WRITABLE_SECRET_KEYS.contains(&key.as_str()) {
            return Err(SettingsError::message(format!(
                "{key} is a secret; set it in the config file or the environment"
            )));
        }
        if READ_ONLY_KEYS.contains(&key.as_str()) {
            return Err(SettingsError::message(format!(
                "{key} is read-only; change it in the config file and restart"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(value: &str) -> JsonValue {
        match JsonValue::from_json_str(value) {
            Ok(value) => value,
            Err(error) => panic!("{value} is not JSON: {error}"),
        }
    }

    #[test]
    fn janitor_modes_and_finite_budgets_validate() {
        for raw in [
            r#"{"janitorMode":"off"}"#,
            r#"{"janitorBudget":{"maxLlmCalls":25,"maxUsd":0.25}}"#,
        ] {
            assert!(parse_patch(&patch(raw)).is_ok());
        }
        for raw in [
            r#"{"janitorMode":"apply"}"#,
            r#"{"janitorBudget":{"maxLlmCalls":-1,"maxUsd":1}}"#,
            r#"{"janitorBudget":{"maxLlmCalls":3}}"#,
        ] {
            assert!(parse_patch(&patch(raw)).is_err());
        }
    }

    #[test]
    fn the_key_space_contains_only_generic_settings() {
        assert_eq!(editable_keys().len(), 47);
        assert_eq!(SECRET_KEYS.len(), 6);
        assert_eq!(WRITABLE_SECRET_KEYS.len(), 3);
        assert_eq!(READ_ONLY_KEYS.len(), 29);
        assert_eq!(editable_keys()[0], "namespaces");
        assert_eq!(editable_keys()[33], "embeddingApiKey");
        assert_eq!(editable_keys()[34], "decisionApiKey");
        assert_eq!(editable_keys()[35], "signalWords");
        assert_eq!(editable_keys()[46], "agentOverrides");
    }

    #[test]
    fn registries_refuse_readonly_secrets_and_unknown_keys() {
        assert_eq!(
            parse_patch(&patch(r#"{"listenPort":9}"#)).map_err(|error| error.to_string()),
            Err("listenPort is read-only; change it in the config file and restart".to_owned())
        );
        assert_eq!(
            parse_patch(&patch(r#"{"databaseUrl":"postgres://u@h/db"}"#))
                .map_err(|error| error.to_string()),
            Err("databaseUrl is a secret; set it in the config file or the environment".to_owned())
        );
        assert_eq!(
            parse_patch(&patch(r#"{"nope":1}"#)).map_err(|error| error.to_string()),
            Err("<root>: Unrecognized key(s) in object: 'nope'".to_owned())
        );
    }

    #[test]
    fn store_only_values_are_checked() {
        assert!(parse_patch(&patch(r#"{"judgeEnabled":"yes"}"#)).is_err());
        assert!(
            parse_patch(&patch(
                r#"{"janitorSchedule":{"enabled":true,"timeOfDay":"25:00"}}"#
            ))
            .is_err()
        );
        assert!(parse_patch(&patch(r#"{"recallJournalRetentionDays":"7"}"#)).is_err());
    }
}
