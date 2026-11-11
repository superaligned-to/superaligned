//! The editable key space and settings-store validation.

use memory_core::js_json::JsonValue;

use crate::config::schema::field_of;
use crate::config::validate::{path_label, validate};

pub use crate::config::schema::{
    EXTRACTION_INSTRUCTION_MAX, NEVER_STORE_MAX, NEVER_STORE_PATTERN_MAX, READ_ONLY_KEYS,
    SECRET_KEYS, WRITABLE_SECRET_KEYS, editable_keys,
};

pub const AUDIT_TAIL: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError {
    message: String,
}

impl From<memory_store::port::StoreError> for SettingsError {
    fn from(err: memory_store::port::StoreError) -> Self {
        Self::message(err.to_string())
    }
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

pub type StoreEntries = Vec<(String, JsonValue)>;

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
/// the order the patch wrote it. The stored bytes depend on it.
fn normalize_store_only(key: &str, value: &JsonValue) -> JsonValue {
    fn entries_of(value: &JsonValue) -> &[(String, JsonValue)] {
        value.as_object().unwrap_or(&[])
    }
    fn number_or_bool(entries: &[(String, JsonValue)], key: &str) -> Option<JsonValue> {
        entries
            .iter()
            .find(|(entry_key, _)| entry_key == key)
            .map(|(_, value)| value.clone())
    }
    match key {
        "extraction_instruction" => match value {
            JsonValue::String(text) => JsonValue::String(text.trim().to_owned()),
            other => other.clone(),
        },
        "signal_words" => {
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
        "agent_overrides" => {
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
    fn the_key_space_contains_only_generic_settings() {
        assert_eq!(editable_keys().len(), 37);
        assert_eq!(SECRET_KEYS.len(), 4);
        assert_eq!(WRITABLE_SECRET_KEYS.len(), 3);
        assert_eq!(READ_ONLY_KEYS.len(), 35);
        assert_eq!(editable_keys()[0], "namespaces");
        assert_eq!(editable_keys()[24], "embedding_api_key");
        assert_eq!(editable_keys()[25], "decision_api_key");
        assert_eq!(editable_keys()[26], "signal_words");
        assert_eq!(editable_keys()[34], "agent_overrides");
        assert_eq!(editable_keys()[35], "recall_include_source");
        assert_eq!(editable_keys()[36], "recall_prompt_min_similarity");
    }

    #[test]
    fn registries_refuse_readonly_secrets_and_unknown_keys() {
        assert_eq!(
            parse_patch(&patch(r#"{"listen_port":9}"#)).map_err(|error| error.to_string()),
            Err("listen_port is read-only; change it in the config file and restart".to_owned())
        );
        assert_eq!(
            parse_patch(&patch(r#"{"database_url":"postgres://u@h/db"}"#))
                .map_err(|error| error.to_string()),
            Err(
                "database_url is a secret; set it in the config file or the environment".to_owned()
            )
        );
        assert_eq!(
            parse_patch(&patch(r#"{"nope":1}"#)).map_err(|error| error.to_string()),
            Err("<root>: Unrecognized key(s) in object: 'nope'".to_owned())
        );
    }

    #[test]
    fn store_only_values_are_checked() {
        assert!(parse_patch(&patch(r#"{"judge_enabled":"yes"}"#)).is_err());
        assert!(parse_patch(&patch(r#"{"recall_journal_retention_days":"7"}"#)).is_err());
    }
}
