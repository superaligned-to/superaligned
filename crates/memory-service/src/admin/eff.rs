use crate::settings::{StoreEntries, effective_get};
use memory_core::js_json::JsonValue;

pub struct Eff<'a>(pub &'a StoreEntries);

impl<'a> Eff<'a> {
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&'a JsonValue> {
        effective_get(self.0, key)
    }

    #[must_use]
    pub fn str(&self, key: &str) -> Option<&'a str> {
        self.get(key).and_then(JsonValue::as_str)
    }

    #[must_use]
    pub fn string(&self, key: &str) -> String {
        self.str(key).unwrap_or_default().to_owned()
    }

    #[must_use]
    pub fn num(&self, key: &str) -> f64 {
        self.get(key).and_then(JsonValue::as_f64).unwrap_or(0.0)
    }

    #[must_use]
    pub fn flag(&self, key: &str) -> bool {
        self.get(key).and_then(JsonValue::as_bool).unwrap_or(false)
    }

    #[must_use]
    pub fn list(&self, key: &str) -> &'a [JsonValue] {
        self.get(key).and_then(JsonValue::as_array).unwrap_or(&[])
    }
}

#[must_use]
pub fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

#[must_use]
pub fn s(text: impl Into<String>) -> JsonValue {
    JsonValue::String(text.into())
}

#[must_use]
pub fn n(value: impl Into<f64>) -> JsonValue {
    JsonValue::Number(value.into())
}

#[must_use]
pub fn arr_s(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(s).collect())
}

pub async fn effective(
    cfg: &crate::config::Config,
) -> Result<StoreEntries, crate::settings::SettingsError> {
    Ok(crate::settings::resolve(
        cfg,
        &crate::settings::read_store_async(&cfg.data_dir).await?,
    ))
}
