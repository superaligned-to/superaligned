//! Request and memory id checks.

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

#[must_use]
pub fn memory_id_shape(id: &str) -> bool {
    let Some(hex) = id.strip_prefix("mem-") else {
        return false;
    };
    (8..=64).contains(&hex.len()) && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn assert_safe_id(id: &Value) -> Result<String, Fault> {
    match id {
        Value::String(s) if memory_id_shape(s) => Ok(s.clone()),
        _ => Err(Fault::bad_request("memory id must match mem-<hex>")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::json::num;

    #[test]
    fn memory_ids_are_mem_and_eight_to_sixty_four_lowercase_hex() {
        assert!(memory_id_shape("mem-0123abcd"));
        assert!(!memory_id_shape("mem-0123ABCD"));
        assert!(!memory_id_shape("mem-0123abc"));
        assert!(!memory_id_shape("mem-../x"));
        assert!(!memory_id_shape(&format!("mem-{}", "a".repeat(65))));
    }

    #[test]
    fn required_text_must_be_a_string_with_something_in_it() {
        assert!(require_text("x", &Value::String(" a ".to_owned())).is_ok());
        assert!(require_text("x", &Value::String("  ".to_owned())).is_err());
        assert!(require_text("x", &num(1.0)).is_err());
    }
}
