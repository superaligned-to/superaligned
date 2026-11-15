use crate::settings::{StoreEntries, effective_get};
use bfm_core::json::num;
use serde_json::Value;

pub struct Eff<'a>(pub &'a StoreEntries);

impl<'a> Eff<'a> {
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&'a Value> {
        effective_get(self.0, key)
    }

    #[must_use]
    pub fn str(&self, key: &str) -> Option<&'a str> {
        self.get(key).and_then(Value::as_str)
    }

    #[must_use]
    pub fn string(&self, key: &str) -> String {
        self.str(key).unwrap_or_default().to_owned()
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
    pub fn list(&self, key: &str) -> &'a [Value] {
        self.get(key)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
    }
}

#[must_use]
pub fn obj(entries: Vec<(&str, Value)>) -> Value {
    Value::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

#[must_use]
pub fn s(text: impl Into<String>) -> Value {
    Value::String(text.into())
}

#[must_use]
pub fn n(value: impl Into<f64>) -> Value {
    num(value.into())
}

#[must_use]
pub fn arr_s(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(s).collect())
}

pub async fn effective(
    cfg: &crate::config::Config,
) -> Result<StoreEntries, crate::settings::SettingsError> {
    Ok(crate::settings::resolve(
        cfg,
        &crate::settings::read_store_async(&cfg.data_dir).await?,
    ))
}
