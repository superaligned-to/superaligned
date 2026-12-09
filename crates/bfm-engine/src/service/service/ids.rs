use serde_json::Value;

use crate::service::fault::Fault;

pub fn require_text(field: &str, val: &Value) -> Result<(), Fault> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Ok(()),
        _ => Err(Fault::bad_request(format!(
            "{field} must be a non-empty string"
        ))),
    }
}

fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

fn is_canonical_lowercase_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, &b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => is_lower_hex(b),
    })
}

#[must_use]
pub fn memory_id_shape(id: &str) -> bool {
    if let Some(hex) = id.strip_prefix("mem-") {
        return (8..=64).contains(&hex.len()) && hex.bytes().all(is_lower_hex);
    }
    is_canonical_lowercase_uuid(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::json::num;

    #[test]
    fn memory_ids_accept_mem_hex_and_canonical_lowercase_uuids() {
        assert!(memory_id_shape("mem-0123abcd"));
        assert!(memory_id_shape("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!memory_id_shape("550E8400-E29B-41D4-A716-446655440000"));
        assert!(!memory_id_shape("550e8400-e29b-41d4-a716-44665544000"));
        assert!(!memory_id_shape("550e8400e29b41d4a716446655440000"));
        assert!(!memory_id_shape("mem-0123ABCD"));
        assert!(!memory_id_shape("mem-0123abc"));
        assert!(!memory_id_shape("mem-../x"));
        assert!(!memory_id_shape("../etc"));
        assert!(!memory_id_shape(&format!("mem-{}", "a".repeat(65))));
    }

    #[test]
    fn required_text_must_be_a_string_with_something_in_it() {
        assert!(require_text("x", &Value::String(" a ".to_owned())).is_ok());
        assert!(require_text("x", &Value::String("  ".to_owned())).is_err());
        assert!(require_text("x", &num(1.0)).is_err());
    }
}
