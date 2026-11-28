use serde_json::Value;

pub fn str_val(value: &str) -> Value {
    Value::String(value.to_owned())
}

pub fn obj(items: Vec<(&str, Value)>) -> Value {
    Value::Object(
        items
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}
