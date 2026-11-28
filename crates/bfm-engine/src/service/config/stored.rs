//! Refusing config keys that must not be stored in the settings file.

use crate::core::toml_json;
use serde_json::{Map, Value};

use super::schema::{SECRET_KEYS, config_keys};

#[must_use]
pub fn stored_settings_refusal(key: &str, body: &str, schema: &str) -> String {
    let parsed = if key.ends_with(".json") {
        serde_json::from_str::<Value>(body).ok()
    } else {
        toml_json::parse(body).ok()
    };
    let known = config_keys();
    let mut kept = Map::new();
    let (mut secret, mut gone) = (Vec::new(), Vec::new());
    if let Some(Value::Object(entries)) = parsed {
        for (k, v) in entries {
            if SECRET_KEYS.contains(&k.as_str()) {
                secret.push(k);
            } else if known.contains(&k.as_str()) {
                kept.insert(k, v);
            } else {
                gone.push(k);
            }
        }
    }
    let mut msg = format!(
        "settings are no longer stored in the database, and {key} still holds some; nothing was changed."
    );
    if kept.is_empty() {
        msg.push_str(" None of them needs copying.");
    } else {
        msg.push_str(&format!(
            " Copy these lines into the config file:\n\n{}\n",
            toml_json::to_string(&Value::Object(kept)).trim_end()
        ));
    }
    if !secret.is_empty() {
        msg.push_str(&format!(
            "\nNot printed because they are secrets: {}. Set them in the config file or the environment.",
            secret.join(", ")
        ));
    }
    if !gone.is_empty() {
        msg.push_str(&format!(
            "\nNo longer settings, so they are dropped: {}.",
            gone.join(", ")
        ));
    }
    msg.push_str(&format!(
        "\nThen delete the stored document and start again:\n\ndelete from {schema}.documents where key in ('state/settings.toml', 'state/settings.json', 'state/settings.json.migrated');"
    ));
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_prints_what_to_copy_and_how_to_delete() {
        let body = "model_fast = \"m-fast\"\nllm_api_key = \"sk-hidden\"\nmmr_lambda = 0.5\nprofiles = [\"coding\"]\n";
        let msg = stored_settings_refusal("state/settings.toml", body, "bfm");
        assert!(msg.contains("model_fast = \"m-fast\""), "{msg}");
        assert!(msg.contains("profiles = [\"coding\"]"), "{msg}");
        assert!(!msg.contains("sk-hidden"), "{msg}");
        assert!(msg.contains("secrets: llm_api_key"), "{msg}");
        assert!(msg.contains("dropped: mmr_lambda"), "{msg}");
        assert!(
            msg.contains("delete from bfm.documents where key in ('state/settings.toml'"),
            "{msg}"
        );
    }

    #[test]
    fn a_legacy_json_document_is_read_too() {
        let msg =
            stored_settings_refusal("state/settings.json", r#"{"backup_pg_dump":false}"#, "s");
        assert!(msg.contains("backup_pg_dump = false"), "{msg}");
        assert!(msg.contains("delete from s.documents"), "{msg}");
    }
}
