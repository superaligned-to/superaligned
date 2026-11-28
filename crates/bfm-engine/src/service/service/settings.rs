//! Effective settings as seen by the service.

use serde_json::Value;

use crate::service::config::Entries;

#[derive(Clone, Debug)]
pub struct Eff(pub Entries);

impl Eff {
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get_key_value(key).map(|(_, v)| v)
    }

    #[must_use]
    pub fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    #[must_use]
    pub fn num(&self, key: &str) -> f64 {
        self.get(key).and_then(Value::as_f64).unwrap_or(0.0)
    }

    #[must_use]
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    #[must_use]
    pub fn list(&self, key: &str) -> &[Value] {
        self.get(key)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
    }
}
