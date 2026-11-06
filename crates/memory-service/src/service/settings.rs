use memory_core::js_json::JsonValue;
use tokio::sync::Mutex;

use crate::settings::{SettingsError, SettingsStore, StoreEntries, WriteOutcome};

pub struct SharedSettings {
    inner: Mutex<SettingsStore>,
}

impl SharedSettings {
    #[must_use]
    pub fn new(store: SettingsStore) -> Self {
        Self {
            inner: Mutex::new(store),
        }
    }

    pub async fn read(&self) -> Eff {
        Eff(self.inner.lock().await.read().clone())
    }

    pub async fn refresh(&self) -> Result<(), SettingsError> {
        self.inner.lock().await.refresh().await
    }

    pub async fn write(
        &self,
        patch: &JsonValue,
        actor: &str,
        at: &str,
    ) -> Result<WriteOutcome, SettingsError> {
        self.inner.lock().await.write(patch, actor, at).await
    }
}

#[derive(Clone, Debug)]
pub struct Eff(pub StoreEntries);

impl Eff {
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    #[must_use]
    pub fn str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(JsonValue::as_str)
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
    pub fn list(&self, key: &str) -> &[JsonValue] {
        self.get(key).and_then(JsonValue::as_array).unwrap_or(&[])
    }
}
