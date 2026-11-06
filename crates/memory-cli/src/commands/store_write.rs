use memory_core::js_json::JsonValue;

pub fn str_val(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

pub fn obj(items: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        items
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

pub fn now_iso() -> String {
    memory_core::temporal::iso_instant(memory_service::settings::now_epoch_ms()).unwrap_or_default()
}
