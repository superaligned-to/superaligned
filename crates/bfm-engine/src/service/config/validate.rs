//! The shared validators: the checks the field table names, for both the
//! config file and the settings patch path.

use crate::core::json::num;
use serde_json::Value;

use super::auth::{validate_tokens, validate_users};
use super::expand_tilde;
use super::schema::{Default, Field, Transform, Validator};

pub(crate) fn path_label(path: &[String]) -> String {
    if path.is_empty() {
        "<root>".to_owned()
    } else {
        path.join(".")
    }
}

pub(crate) fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(crate) fn issue(issues: &mut Vec<String>, path: &[String], message: impl AsRef<str>) {
    issues.push(format!("{}: {}", path_label(path), message.as_ref()));
}

fn apply_transform(transform: Transform, value: &str) -> String {
    match transform {
        Transform::Keep => value.to_owned(),
        // The home a caller passes steers discovery only; `~` always resolves against the real home.
        Transform::ExpandTilde => expand_tilde(value),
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
    value: &Value,
    issues: &mut Vec<String>,
) -> Option<Value> {
    match validator {
        Validator::Str { min1, transform } => match value {
            Value::String(text) => {
                if min1 && text.is_empty() {
                    issue(issues, path, "String must contain at least 1 character(s)");
                    return None;
                }
                Some(Value::String(apply_transform(transform, text)))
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
        Validator::Intish { min, max } => {
            let number = match value {
                Value::Number(number) => number.as_f64(),
                Value::String(text) => Some(js_number(text)),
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
                    format!("must be an integer in [{min}, {max}], got {}", value),
                );
                return None;
            }
            Some(num(number))
        }
        Validator::Url { transform } => match value {
            Value::String(text) => match url::Url::parse(text) {
                Ok(u) if matches!(u.scheme(), "http" | "https") => {
                    Some(Value::String(apply_transform(transform, text)))
                }
                Ok(_) => {
                    issue(issues, path, "must be an http or https url");
                    None
                }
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
            Value::String(text) => {
                if url::Url::parse(text).is_err() {
                    issue(issues, path, "Invalid url");
                    return None;
                }
                if !prefixes.iter().any(|prefix| text.starts_with(prefix)) {
                    issue(issues, path, message);
                    return None;
                }
                Some(Value::String(text.clone()))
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
            Value::String(text) if values.contains(&text.as_str()) => {
                Some(Value::String(text.clone()))
            }
            // A string outside the set is zod's `invalid_enum_value`, which
            // single-quotes the received text; anything else is its
            // `invalid_type`, which names the type instead.
            Value::String(text) => {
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
        Validator::Users => {
            let before = issues.len();
            validate_users(path, value, issues);
            store_validated(issues, before, value)
        }
        Validator::Tokens => {
            let before = issues.len();
            validate_tokens(path, value, issues);
            store_validated(issues, before, value)
        }
    }
}

fn store_validated(issues: &[String], before: usize, value: &Value) -> Option<Value> {
    if issues.len() == before {
        Some(value.clone())
    } else {
        None
    }
}

pub(crate) fn default_value(field: &Field) -> Option<Value> {
    match field.default {
        Default::None => None,
        Default::Str(value) => {
            let transform = match field.validator {
                Validator::Str { transform, .. } | Validator::Url { transform } => transform,
                _ => Transform::Keep,
            };
            Some(Value::String(apply_transform(transform, value)))
        }
        Default::Int(value) => Some(num(value as f64)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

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
        assert_eq!(type_name(&Value::Null), "null");
        assert_eq!(type_name(&Value::Bool(true)), "boolean");
        assert_eq!(type_name(&num(1.0)), "number");
        assert_eq!(type_name(&Value::String("x".to_owned())), "string");
        assert_eq!(type_name(&Value::Array(Vec::new())), "array");
        assert_eq!(type_name(&Value::Object(Map::new())), "object");
    }
}
