//! The settings view: the values the server runs with, where each came from,
//! and what the pipeline does with them.

use crate::core::access::{Admin, CatalogPermit};
use crate::store::port::StoreError;
use serde_json::{Map, Value};

use crate::service::audit::{AUDIT_TAIL, read_audit_tail};
use crate::service::config::ingest::{
    BUFFER_MAX_MINUTES, BUFFER_MAX_TURNS, EXTRACTION_MIN_CHARS, default_signal_words,
    describe_routes, extraction_guidance, extraction_instruction,
};
use crate::service::config::{Config, Entries, effective};
use crate::service::service::SEMANTIC_DEDUP_THRESHOLD;

pub use crate::service::config::schema::{
    READ_ONLY_KEYS, SECRET_KEYS, WRITABLE_SECRET_KEYS, editable_keys,
};

pub type Source = &'static str;

#[derive(Debug, Clone)]
pub struct SettingsView {
    pub values: Map<String, Value>,
    pub sources: Vec<(String, Source)>,
    pub read_only: Map<String, Value>,
    pub secrets: Vec<(String, &'static str)>,
    pub narrative: Vec<String>,
    pub audit: Vec<Value>,
}

#[must_use]
pub fn secret_presence(key: &str, effective: &Entries) -> &'static str {
    match effective.get(key) {
        None | Some(Value::Null) => "unset",
        Some(Value::String(text)) if text.is_empty() => "unset",
        Some(_) => "set",
    }
}

pub async fn describe_settings(
    _p: CatalogPermit<'_, Admin>,
    config: &Config,
) -> Result<SettingsView, StoreError> {
    let effective = effective(config);
    let config_object = config.to_json_value();
    let mut values = Map::new();
    let mut sources: Vec<(String, Source)> = Vec::new();
    for key in editable_keys() {
        let value = if SECRET_KEYS.contains(&key) {
            Value::Null
        } else {
            effective.get(key).cloned().unwrap_or(Value::Null)
        };
        values.insert(key.to_owned(), value);
        let source = if config_object.get(key).is_some() {
            "config"
        } else {
            "default"
        };
        sources.push((key.to_owned(), source));
    }
    let mut read_only = Map::new();
    for key in READ_ONLY_KEYS {
        if let Some(value) = config_object.get(key) {
            read_only.insert(key.to_owned(), value.clone());
        }
    }
    let secrets = SECRET_KEYS
        .iter()
        .map(|key| ((*key).to_owned(), secret_presence(key, &effective)))
        .collect();
    Ok(SettingsView {
        values,
        sources,
        read_only,
        secrets,
        narrative: narrative(&effective),
        audit: read_audit_tail(&config.data_dir, AUDIT_TAIL).await?,
    })
}

#[must_use]
pub fn now_epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as f64)
        .unwrap_or(0.0)
}

fn plural(n: u32, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

#[must_use]
pub fn narrative(effective: &Entries) -> Vec<String> {
    let text = |key: &str| -> String {
        match effective.get(key) {
            Some(Value::String(value)) => value.clone(),
            _ => String::new(),
        }
    };
    let number = |key: &str| -> u32 {
        effective
            .get(key)
            .and_then(Value::as_f64)
            .filter(|v| *v >= 0.0)
            .map_or(0, |v| v as u32)
    };
    let flag = |key: &str| -> bool { matches!(effective.get(key), Some(Value::Bool(true))) };
    let list = |key: &str| -> Vec<String> {
        match effective.get(key) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        }
    };
    let min_chars = format!(
        "A session's turns are held until they add up to {EXTRACTION_MIN_CHARS} characters; below that nothing is sent."
    );
    let high = list_of_signal(effective, "high");
    let default_high: Vec<&str> = default_signal_words()[0].1.clone();
    let phrases = if high == default_high {
        "a high-signal phrase (a decision, a commitment, a correction or a rule)".to_owned()
    } else {
        format!(
            "one of {}",
            plural(high.len() as u32, "operator-defined high-signal phrase")
        )
    };
    let trigger = format!(
        "Once past that, the session is sent to extraction as soon as a turn carries {phrases}, \
         or after {}, or after {}, whichever comes first.",
        plural(BUFFER_MAX_TURNS, "turn"),
        plural(BUFFER_MAX_MINUTES as u32, "minute")
    );
    let instruction = if [extraction_instruction(), extraction_guidance()]
        .contains(&text("extraction_instruction"))
    {
        "the built-in instruction"
    } else {
        "a custom instruction"
    };
    let routes = describe_routes(effective);
    let (extraction_route, judge_route) = (&routes[0], &routes[1]);
    let extraction = format!(
        "Extraction runs on {} with {instruction}.",
        extraction_route.trim_start_matches("extraction: ")
    );
    let judge = if flag("judge_enabled") {
        format!(
            "Each extracted fact is then judged for durability on {}; a fact that will not matter in a month is refused.",
            judge_route.trim_start_matches("judge: ")
        )
    } else {
        "The durability judge is off; every extracted fact that passes screening is written."
            .to_owned()
    };
    let never_store = list("never_store_patterns");
    let screening = if never_store.is_empty() {
        "Facts are screened against the built-in credential shapes only.".to_owned()
    } else {
        format!(
            "Facts are screened against the built-in credential shapes plus {}.",
            plural(never_store.len() as u32, "operator pattern")
        )
    };
    let dedup = format!(
        "A fact at or above {} similarity to an existing memory is treated as a duplicate and not written again.",
        SEMANTIC_DEDUP_THRESHOLD
    );
    let queue = format!(
        "The ingest log keeps refused text for {} and its entries for {}.",
        plural(number("ingest_log_retention_days"), "day"),
        plural(number("ingest_log_max_age_days"), "day")
    );
    let corrections = if flag("corrections_enabled") {
        "Detected corrections are applied to the memories they name, and the ledger records each application."
            .to_owned()
    } else {
        "Detected corrections are recorded in the ledger; applying them is off.".to_owned()
    };
    vec![
        min_chars,
        trigger,
        extraction,
        judge,
        screening,
        dedup,
        queue,
        corrections,
    ]
}

fn list_of_signal<'a>(effective: &'a Entries, level: &str) -> Vec<&'a str> {
    match effective.get("signal_words").and_then(Value::as_object) {
        Some(entries) => entries
            .get_key_value(level)
            .and_then(|(_, value)| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<&str>>()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_narrative_names_the_resolved_route_of_each_job() {
        let effective: Entries = vec![
            ("model_fast".to_owned(), Value::String("f".to_owned())),
            ("judge_enabled".to_owned(), Value::Bool(true)),
            ("judge_model".to_owned(), Value::String("j".to_owned())),
        ]
        .into_iter()
        .collect();
        let text = narrative(&effective).join("\n");
        assert!(text.contains("Extraction runs on f"), "{text}");
        assert!(text.contains("judged for durability on j"), "{text}");
    }
}
