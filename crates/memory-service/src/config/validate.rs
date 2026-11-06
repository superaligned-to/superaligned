//! The shared validators: the checks the field table names, for both the
//! config file and the settings patch path.
//!
//! Config refusals are fixture-locked to zod's wording and issue order; the
//! settings-only variants below reuse the same issue channel so a settings
//! patch reports in the same idiom, without a second validator table.

use memory_core::js_json::JsonValue;

use super::expand_tilde;
use super::schema::{Default, Field, NAMESPACE_PROPERTIES, Transform, Validator};
use crate::signal::{SIGNAL_WORD_LEN_MAX, SIGNAL_WORDS_MAX};

// ---------------------------------------------------------------------------

// Validation. One issue per failed field, in schema order, each already
// labelled the way zod labels it after `path.join(".")`.

pub(crate) fn path_label(path: &[String]) -> String {
    if path.is_empty() {
        "<root>".to_owned()
    } else {
        path.join(".")
    }
}

pub(crate) fn type_name(value: &JsonValue) -> &'static str {
    match value {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

pub(crate) fn issue(issues: &mut Vec<String>, path: &[String], message: impl AsRef<str>) {
    issues.push(format!("{}: {}", path_label(path), message.as_ref()));
}

fn apply_transform(transform: Transform, value: &str) -> String {
    match transform {
        Transform::Keep => value.to_owned(),
        // Node's `expandTilde` always resolves against `os.homedir()`; the
        // `home` a caller passes steers discovery only. The lane's recorded
        // defaults depend on that split.
        Transform::ExpandTilde => expand_tilde(value),
        Transform::StripTrailingSlashes => value.trim_end_matches('/').to_owned(),
    }
}

/// JavaScript's `Number(text)`, the one coercion `intish`/`ratio` run on a
/// string: empty is zero, `0x`/`0b`/`0o` literals are accepted, `Infinity` is
/// spelled out, and everything Rust's parser accepts but JavaScript does not
/// (`inf`, `nan`, `1_000`) is a NaN here too.
fn js_number(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    let lowered = trimmed.to_lowercase();
    match lowered.as_str() {
        "infinity" | "+infinity" => return f64::INFINITY,
        "-infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
        if lowered.len() > 2
            && lowered.starts_with(prefix)
            && let Ok(value) = u128::from_str_radix(&lowered[2..], radix)
        {
            return value as f64;
        }
    }
    match trimmed.parse::<f64>() {
        Ok(value) if value.is_finite() => value,
        _ => f64::NAN,
    }
}

/// zod's `util.joinValues`: every option single-quoted, ` | `-joined.
pub(crate) fn enum_values(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| format!("'{value}'"))
        .collect::<Vec<_>>()
        .join(" | ")
}

fn is_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

pub(crate) fn validate(
    path: &mut Vec<String>,
    validator: Validator,
    value: &JsonValue,
    issues: &mut Vec<String>,
) -> Option<JsonValue> {
    match validator {
        Validator::Str { min1, transform } => match value {
            JsonValue::String(text) => {
                if min1 && text.is_empty() {
                    issue(issues, path, "String must contain at least 1 character(s)");
                    return None;
                }
                Some(JsonValue::String(apply_transform(transform, text)))
            }
            other => {
                issue(
                    issues,
                    path,
                    format!("Expected string, received {}", type_name(other)),
                );
                None
            }
        },
        Validator::Boolish => match value {
            JsonValue::Bool(flag) => Some(JsonValue::Bool(*flag)),
            JsonValue::String(text) => match text.trim().to_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Some(JsonValue::Bool(true)),
                "false" | "0" | "no" | "off" => Some(JsonValue::Bool(false)),
                _ => {
                    issue(
                        issues,
                        path,
                        format!("not a boolean: {}", value.to_json_string()),
                    );
                    None
                }
            },
            // The union of boolean and string has no branch for anything else.
            _ => {
                issue(issues, path, "Invalid input");
                None
            }
        },
        Validator::Intish { min, max } => {
            let number = match value {
                JsonValue::Number(number) => Some(*number),
                JsonValue::String(text) => Some(js_number(text)),
                _ => None,
            };
            let Some(number) = number else {
                issue(issues, path, "Invalid input");
                return None;
            };
            if !is_integer(number) || number < min as f64 || number > max as f64 {
                issue(
                    issues,
                    path,
                    format!(
                        "must be an integer in [{min}, {max}], got {}",
                        value.to_json_string()
                    ),
                );
                return None;
            }
            Some(JsonValue::Number(number))
        }
        Validator::Ratio => {
            let number = match value {
                JsonValue::Number(number) => Some(*number),
                JsonValue::String(text) => Some(js_number(text)),
                _ => None,
            };
            let Some(number) = number else {
                issue(issues, path, "Invalid input");
                return None;
            };
            if !number.is_finite() || number < 0.0 || number > 1.0 {
                issue(issues, path, "must be a number in [0, 1]");
                return None;
            }
            Some(JsonValue::Number(number))
        }
        Validator::Url { transform } => match value {
            JsonValue::String(text) => match url::Url::parse(text) {
                Ok(_) => Some(JsonValue::String(apply_transform(transform, text))),
                Err(_) => {
                    issue(issues, path, "Invalid url");
                    None
                }
            },
            other => {
                issue(
                    issues,
                    path,
                    format!("Expected string, received {}", type_name(other)),
                );
                None
            }
        },
        Validator::UrlProtocol { prefixes, message } => match value {
            JsonValue::String(text) => {
                if url::Url::parse(text).is_err() {
                    issue(issues, path, "Invalid url");
                    return None;
                }
                if !prefixes.iter().any(|prefix| text.starts_with(prefix)) {
                    issue(issues, path, message);
                    return None;
                }
                Some(JsonValue::String(text.clone()))
            }
            other => {
                issue(
                    issues,
                    path,
                    format!("Expected string, received {}", type_name(other)),
                );
                None
            }
        },
        Validator::Enum(values) => match value {
            JsonValue::String(text) if values.contains(&text.as_str()) => {
                Some(JsonValue::String(text.clone()))
            }
            // A string outside the set is zod's `invalid_enum_value`, which
            // single-quotes the received text; anything else is its
            // `invalid_type`, which names the type instead.
            JsonValue::String(text) => {
                issue(
                    issues,
                    path,
                    format!(
                        "Invalid enum value. Expected {}, received '{text}'",
                        enum_values(values)
                    ),
                );
                None
            }
            other => {
                issue(
                    issues,
                    path,
                    format!(
                        "Expected {}, received {}",
                        enum_values(values),
                        type_name(other)
                    ),
                );
                None
            }
        },
        Validator::StrList { min1 } => match value {
            JsonValue::Array(items) => {
                let before = issues.len();
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    path.push(index.to_string());
                    match item {
                        JsonValue::String(text) => {
                            if min1 && text.is_empty() {
                                issue(issues, path, "String must contain at least 1 character(s)");
                            } else {
                                out.push(JsonValue::String(text.clone()));
                            }
                        }
                        other => issue(
                            issues,
                            path,
                            format!("Expected string, received {}", type_name(other)),
                        ),
                    }
                    path.pop();
                }
                if issues.len() == before {
                    Some(JsonValue::Array(out))
                } else {
                    None
                }
            }
            other => {
                issue(
                    issues,
                    path,
                    format!("Expected array, received {}", type_name(other)),
                );
                None
            }
        },
        Validator::Namespaces => match value {
            JsonValue::Array(items) => {
                let before = issues.len();
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    path.push(index.to_string());
                    if let JsonValue::Object(entries) = item {
                        let element_before = issues.len();
                        let mut name = None;
                        path.push("name".to_owned());
                        match entries.iter().find(|(key, _)| key == "name") {
                            None => issue(issues, path, "Required"),
                            Some((_, value)) => {
                                name = validate(
                                    path,
                                    Validator::Str {
                                        min1: true,
                                        transform: Transform::Keep,
                                    },
                                    value,
                                    issues,
                                );
                            }
                        }
                        path.pop();
                        let unknown: Vec<String> = entries
                            .iter()
                            .map(|(key, _)| key)
                            .filter(|key| !NAMESPACE_PROPERTIES.contains(&key.as_str()))
                            .map(|key| format!("'{key}'"))
                            .collect();
                        if !unknown.is_empty() {
                            issue(
                                issues,
                                path,
                                format!("Unrecognized key(s) in object: {}", unknown.join(", ")),
                            );
                        }
                        if issues.len() == element_before
                            && let Some(JsonValue::String(name)) = name
                        {
                            out.push(JsonValue::Object(vec![(
                                "name".to_owned(),
                                JsonValue::String(name),
                            )]));
                        }
                    } else {
                        issue(
                            issues,
                            path,
                            format!("Expected object, received {}", type_name(item)),
                        );
                    }
                    path.pop();
                }
                if issues.len() == before {
                    Some(JsonValue::Array(out))
                } else {
                    None
                }
            }
            other => {
                issue(
                    issues,
                    path,
                    format!("Expected array, received {}", type_name(other)),
                );
                None
            }
        },
        Validator::StrictNumber { min, max } => {
            let before = issues.len();
            validate_store_number(path, value, min, max, issues);
            store_validated(issues, before, value)
        }
        Validator::StrictBool => {
            let before = issues.len();
            validate_store_bool(path, value, issues);
            store_validated(issues, before, value)
        }
        Validator::TrimmedStr { min, max } => {
            let before = issues.len();
            validate_trimmed_string(path, value, min, max, issues);
            store_validated(issues, before, value)
        }
        Validator::BoundedStrList {
            item_min,
            item_max,
            list_max,
            trim,
        } => {
            let before = issues.len();
            validate_string_list(path, value, item_min, item_max, list_max, trim, issues);
            store_validated(issues, before, value)
        }
        Validator::SignalWords => {
            let before = issues.len();
            validate_signal_words(path, value, issues);
            store_validated(issues, before, value)
        }
        Validator::JanitorSchedule => {
            let before = issues.len();
            validate_janitor_schedule(path, value, issues);
            store_validated(issues, before, value)
        }
        Validator::JanitorMode => match value.as_str() {
            Some("auto" | "propose" | "off") => Some(value.clone()),
            _ => {
                issue(issues, path, "Expected auto, propose, or off");
                None
            }
        },
        Validator::JanitorBudget => {
            let before = issues.len();
            validate_janitor_budget(path, value, issues);
            store_validated(issues, before, value)
        }
        Validator::AgentOverrides => {
            let before = issues.len();
            crate::agent_settings::validate_agent_overrides(path, value, issues);
            store_validated(issues, before, value)
        }
        Validator::Any => Some(value.clone()),
    }
}

fn store_validated(issues: &[String], before: usize, value: &JsonValue) -> Option<JsonValue> {
    if issues.len() == before {
        Some(value.clone())
    } else {
        None
    }
}

pub(crate) fn default_value(field: &Field) -> Option<JsonValue> {
    match field.default {
        Default::None => None,
        Default::Str(value) => {
            let transform = match field.validator {
                Validator::Str { transform, .. } | Validator::Url { transform } => transform,
                _ => Transform::Keep,
            };
            Some(JsonValue::String(apply_transform(transform, value)))
        }
        Default::Bool(value) => Some(JsonValue::Bool(value)),
        Default::Int(value) => Some(JsonValue::Number(value as f64)),
        Default::Ratio(value) => Some(JsonValue::Number(value)),
        Default::EmptyList => Some(JsonValue::Array(Vec::new())),
        Default::StrList(values) => Some(JsonValue::Array(
            values
                .iter()
                .map(|value| JsonValue::String((*value).to_owned()))
                .collect(),
        )),
    }
}

/// A `z.number().int().min().max()` value: numbers only, unlike the config's
/// `intish`.
fn validate_store_number(
    path: &[String],
    value: &JsonValue,
    min: f64,
    max: f64,
    issues: &mut Vec<String>,
) {
    match value {
        JsonValue::Number(number) => {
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
            } else if number.fract() != 0.0 {
                issue(issues, path, "Expected integer, received float");
            }
        }
        other => issue(
            issues,
            path,
            format!("Expected number, received {}", type_name(other)),
        ),
    }
}

fn validate_store_bool(path: &[String], value: &JsonValue, issues: &mut Vec<String>) {
    if !matches!(value, JsonValue::Bool(_)) {
        issue(
            issues,
            path,
            format!("Expected boolean, received {}", type_name(value)),
        );
    }
}

/// `z.string().trim().min(1).max(n)`: the trimmed length is the test.
fn validate_trimmed_string(
    path: &[String],
    value: &JsonValue,
    min: usize,
    max: usize,
    issues: &mut Vec<String>,
) {
    match value {
        JsonValue::String(text) => {
            let trimmed = text.trim();
            if trimmed.len() < min {
                issue(
                    issues,
                    path,
                    format!("String must contain at least {min} character(s)"),
                );
            } else if trimmed.len() > max {
                issue(
                    issues,
                    path,
                    format!("String must contain at most {max} character(s)"),
                );
            }
        }
        other => issue(
            issues,
            path,
            format!("Expected string, received {}", type_name(other)),
        ),
    }
}

/// A `z.string().min(1).max(n)` list, element-wise, with the array ceiling.
fn validate_string_list(
    path: &mut Vec<String>,
    value: &JsonValue,
    item_min: usize,
    item_max: usize,
    list_max: usize,
    trim: bool,
    issues: &mut Vec<String>,
) {
    let JsonValue::Array(items) = value else {
        issue(
            issues,
            path,
            format!("Expected array, received {}", type_name(value)),
        );
        return;
    };
    if items.len() > list_max {
        issue(
            issues,
            path,
            format!("Array must contain at most {list_max} element(s)"),
        );
    }
    for (index, item) in items.iter().enumerate() {
        path.push(index.to_string());
        match item {
            JsonValue::String(text) => {
                let checked = if trim { text.trim() } else { text.as_str() };
                if checked.len() < item_min {
                    issue(
                        issues,
                        path,
                        format!("String must contain at least {item_min} character(s)"),
                    );
                } else if checked.len() > item_max {
                    issue(
                        issues,
                        path,
                        format!("String must contain at most {item_max} character(s)"),
                    );
                }
            }
            other => issue(
                issues,
                path,
                format!("Expected string, received {}", type_name(other)),
            ),
        }
        path.pop();
    }
}

fn validate_signal_words(path: &mut Vec<String>, value: &JsonValue, issues: &mut Vec<String>) {
    let JsonValue::Object(entries) = value else {
        issue(
            issues,
            path,
            format!("Expected object, received {}", type_name(value)),
        );
        return;
    };
    for level in crate::signal::LEVELS {
        path.push(level.to_owned());
        match entries.iter().find(|(key, _)| key == level) {
            None => issue(issues, path, "Required"),
            Some((_, list)) => validate_string_list(
                path,
                list,
                1,
                SIGNAL_WORD_LEN_MAX,
                SIGNAL_WORDS_MAX,
                true,
                issues,
            ),
        }
        path.pop();
    }
    let unknown: Vec<String> = entries
        .iter()
        .map(|(key, _)| key)
        .filter(|key| !crate::signal::LEVELS.contains(&key.as_str()))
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

fn validate_janitor_schedule(path: &mut Vec<String>, value: &JsonValue, issues: &mut Vec<String>) {
    let JsonValue::Object(entries) = value else {
        issue(
            issues,
            path,
            format!("Expected object, received {}", type_name(value)),
        );
        return;
    };
    path.push("enabled".to_owned());
    match entries.iter().find(|(key, _)| key == "enabled") {
        None => issue(issues, path, "Required"),
        Some((_, value)) => validate_store_bool(path, value, issues),
    }
    path.pop();
    if let Some((_, cron)) = entries.iter().find(|(key, _)| key == "cron") {
        path.push("cron".to_owned());
        match cron {
            JsonValue::String(text) => {
                let trimmed = text.trim();
                if trimmed.len() > 120 {
                    issue(issues, path, "String must contain at most 120 character(s)");
                } else if !crate::janitor_cron::valid_cron(trimmed) {
                    issue(
                        issues,
                        path,
                        "Use a valid five-field cron expression: minute hour day month weekday",
                    );
                }
            }
            other => issue(
                issues,
                path,
                format!("Expected string, received {}", type_name(other)),
            ),
        }
        path.pop();
    }
    if let Some((_, days)) = entries.iter().find(|(key, _)| key == "daysOfWeek") {
        path.push("daysOfWeek".to_owned());
        match days {
            JsonValue::Array(items) => {
                if items.is_empty() {
                    issue(issues, path, "Array must contain at least 1 element(s)");
                }
                if items.len() > 7 {
                    issue(issues, path, "Array must contain at most 7 element(s)");
                }
                for (index, item) in items.iter().enumerate() {
                    path.push(index.to_string());
                    match item {
                        JsonValue::Number(number) => {
                            if *number < 0.0 {
                                issue(issues, path, "Number must be greater than or equal to 0");
                            } else if *number > 6.0 {
                                issue(issues, path, "Number must be less than or equal to 6");
                            } else if number.fract() != 0.0 {
                                issue(issues, path, "Expected integer, received float");
                            }
                        }
                        other => issue(
                            issues,
                            path,
                            format!("Expected number, received {}", type_name(other)),
                        ),
                    }
                    path.pop();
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
    if let Some((_, window)) = entries.iter().find(|(key, _)| key == "windowMinutes") {
        path.push("windowMinutes".to_owned());
        validate_store_number(path, window, 1.0, 1440.0, issues);
        path.pop();
    }
    if let Some((_, namespaces)) = entries.iter().find(|(key, _)| key == "namespaces") {
        path.push("namespaces".to_owned());
        validate_string_list(path, namespaces, 1, usize::MAX, 100, false, issues);
        path.pop();
    }
    path.push("timeOfDay".to_owned());
    match entries.iter().find(|(key, _)| key == "timeOfDay") {
        None => issue(issues, path, "Required"),
        Some((_, value)) => match value {
            JsonValue::String(text) => {
                if !is_hh_mm(text) {
                    issue(issues, path, "takes HH:MM, 24-hour");
                }
            }
            other => issue(
                issues,
                path,
                format!("Expected string, received {}", type_name(other)),
            ),
        },
    }
    path.pop();
    let known = [
        "enabled",
        "cron",
        "daysOfWeek",
        "windowMinutes",
        "namespaces",
        "timeOfDay",
    ];
    let unknown: Vec<String> = entries
        .iter()
        .map(|(key, _)| key)
        .filter(|key| !known.contains(&key.as_str()))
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

/// `^([01]\d|2[0-3]):[0-5]\d$` — ASCII digits, no trim.
fn is_hh_mm(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let hour_ok = (bytes[0] == b'0' || bytes[0] == b'1') && bytes[1].is_ascii_digit()
        || (bytes[0] == b'2' && matches!(bytes[1], b'0' | b'1' | b'2' | b'3'));
    hour_ok && bytes[3].is_ascii_digit() && (b'0'..=b'5').contains(&bytes[4])
}

fn validate_janitor_budget(path: &mut Vec<String>, value: &JsonValue, issues: &mut Vec<String>) {
    let JsonValue::Object(entries) = value else {
        issue(issues, path, "Expected object");
        return;
    };
    for (key, max) in [("maxLlmCalls", 10000.0), ("maxUsd", 1000.0)] {
        path.push(key.to_owned());
        match entries.iter().find(|(k, _)| k == key) {
            None => issue(issues, path, "Required"),
            Some((_, v)) if key == "maxUsd" => match v.as_f64() {
                Some(n) if n.is_finite() && (0.0..=max).contains(&n) => {}
                _ => issue(issues, path, "Expected a finite budget between 0 and 1000"),
            },
            Some((_, v)) => validate_store_number(path, v, 0.0, max, issues),
        }
        path.pop();
    }
    if entries
        .iter()
        .any(|(k, _)| k != "maxLlmCalls" && k != "maxUsd")
    {
        issue(issues, path, "Unrecognized budget key");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_number_coercion_matches_number_text() {
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number(" 12 "), 12.0);
        assert_eq!(js_number("3.7"), 3.7);
        assert_eq!(js_number("1e3"), 1000.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert_eq!(js_number("0b101"), 5.0);
        assert_eq!(js_number("0o17"), 15.0);
        assert_eq!(js_number("Infinity"), f64::INFINITY);
        assert_eq!(js_number("-Infinity"), f64::NEG_INFINITY);
        assert!(js_number("abc").is_nan());
        assert!(
            js_number("inf").is_nan(),
            "Rust's inf is not JavaScript's Infinity"
        );
        assert!(js_number("nan").is_nan());
        assert!(js_number("1_000").is_nan());
    }

    #[test]
    fn type_names_are_zods() {
        assert_eq!(type_name(&JsonValue::Null), "null");
        assert_eq!(type_name(&JsonValue::Bool(true)), "boolean");
        assert_eq!(type_name(&JsonValue::Number(1.0)), "number");
        assert_eq!(type_name(&JsonValue::String("x".to_owned())), "string");
        assert_eq!(type_name(&JsonValue::Array(Vec::new())), "array");
        assert_eq!(type_name(&JsonValue::Object(Vec::new())), "object");
    }

    #[test]
    fn the_trailing_slash_transform_strips_every_slash() {
        assert_eq!(
            apply_transform(Transform::StripTrailingSlashes, "https://x/"),
            "https://x"
        );
        assert_eq!(
            apply_transform(Transform::StripTrailingSlashes, "https://x///"),
            "https://x"
        );
        assert_eq!(apply_transform(Transform::Keep, "https://x/"), "https://x/");
    }
}
