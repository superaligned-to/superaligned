//! Parsing the text and instant filters a request carries.

use bfm_core::temporal::parse_instant;
use serde_json::Value;

use crate::fault::Fault;

pub fn request_text(name: &str, val: Option<&Value>) -> Result<Option<String>, Fault> {
    match val {
        None => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.clone())),
        Some(_) => Err(Fault::range(format!("{name} must be a non-empty string"))),
    }
}

pub fn request_instant(name: &str, val: Option<&Value>) -> Result<Option<String>, Fault> {
    match val {
        None => Ok(None),
        Some(Value::String(s)) if parse_instant(s).is_some_and(f64::is_finite) => {
            Ok(Some(s.clone()))
        }
        Some(_) => Err(Fault::range(format!("{name} must be an ISO instant"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_must_be_a_non_empty_string_when_present() {
        assert_eq!(request_text("x", None), Ok(None));
        let s = Value::String("a".to_owned());
        assert_eq!(request_text("x", Some(&s)), Ok(Some("a".to_owned())));
        let e = Value::String(String::new());
        assert_eq!(
            request_text("x", Some(&e)),
            Err(Fault::range("x must be a non-empty string"))
        );
        assert!(request_text("x", Some(&Value::Null)).is_err());
    }

    #[test]
    fn instants_must_parse() {
        let ok = Value::String("2026-01-01T00:00:00.000Z".to_owned());
        assert!(request_instant("since", Some(&ok)).is_ok());
        let bad = Value::String("nope".to_owned());
        assert_eq!(
            request_instant("since", Some(&bad)),
            Err(Fault::range("since must be an ISO instant"))
        );
    }
}
