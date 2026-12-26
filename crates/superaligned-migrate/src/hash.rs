use std::collections::BTreeMap;

use chrono::SecondsFormat;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

#[must_use]
pub fn normalize_content(content: &str) -> String {
    let lines: Vec<&str> = content.split('\n').map(str::trim_end).collect();
    let joined = lines.join("\n");
    collapse_newline_runs(joined.trim())
}

#[must_use]
pub fn compute_content_hash(content: &str) -> String {
    sha256_hex(&normalize_content(content))
}

#[must_use]
pub fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    const HEX: [u8; 16] = *b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    hex
}

#[must_use]
pub fn operations_hash(ops: &[Value]) -> String {
    let mut hash = sha256_hex(&serde_json::to_string(ops).unwrap_or_default());
    hash.truncate(16);
    hash
}

fn collapse_newline_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for character in text.chars() {
        if character == '\n' {
            run += 1;
            if run <= 2 {
                out.push('\n');
            }
        } else {
            run = 0;
            out.push(character);
        }
    }
    out
}

#[must_use]
pub fn canonical_opt_instant(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    match chrono::DateTime::parse_from_rfc3339(trimmed) {
        Ok(dt) => Some(
            dt.with_timezone(&chrono::Utc)
                .to_rfc3339_opts(SecondsFormat::Millis, true),
        ),
        Err(_) => Some(trimmed.to_owned()),
    }
}

#[must_use]
pub fn normalized_entity_name(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn canonicalize_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let sorted: BTreeMap<&str, Value> = map
                .iter()
                .map(|(k, v)| (k.as_str(), canonicalize_value(v)))
                .collect();
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k.to_owned(), v);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_value).collect()),
        other => other.clone(),
    }
}

#[must_use]
pub fn canonical_json_string(val: &Value) -> String {
    serde_json::to_string(&canonicalize_value(val)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn content_hash_matches_engine_normalization() {
        assert_eq!(
            compute_content_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            compute_content_hash("port 3000"),
            compute_content_hash("port 3000   \n")
        );
        assert_eq!(normalize_content("a   \n\n\n\nb  "), "a\n\nb");
    }

    #[test]
    fn canonical_instant_normalizes_utc_millis() {
        assert_eq!(
            canonical_opt_instant(Some("2026-01-01T00:00:00Z")),
            canonical_opt_instant(Some("2026-01-01T00:00:00.000+00:00"))
        );
        assert_eq!(canonical_opt_instant(Some("   ")), None);
    }

    #[test]
    fn canonical_json_is_key_order_independent() {
        let a = json!({"b": 1, "a": {"y": true, "x": 2}});
        let b = json!({"a": {"x": 2, "y": true}, "b": 1});
        assert_eq!(canonical_json_string(&a), canonical_json_string(&b));
    }
}
