use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value};

use crate::js_json::JsonValue;

pub fn parse(text: &str) -> Result<JsonValue, String> {
    let doc: DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    Ok(table_to_json(doc.as_table()))
}

#[must_use]
pub fn to_string(val: &JsonValue) -> String {
    let mut doc = DocumentMut::new();
    if let JsonValue::Object(entries) = val {
        fill(doc.as_table_mut(), entries);
    }
    doc.to_string()
}

fn table_to_json(t: &Table) -> JsonValue {
    JsonValue::Object(
        t.iter()
            .filter_map(|(k, i)| item_to_json(i).map(|v| (k.to_owned(), v)))
            .collect(),
    )
}

fn item_to_json(i: &Item) -> Option<JsonValue> {
    match i {
        Item::None => None,
        Item::Value(v) => Some(value_to_json(v)),
        Item::Table(t) => Some(table_to_json(t)),
        Item::ArrayOfTables(a) => Some(JsonValue::Array(a.iter().map(table_to_json).collect())),
    }
}

fn value_to_json(v: &Value) -> JsonValue {
    match v {
        Value::String(s) => JsonValue::String(s.value().clone()),
        Value::Integer(n) => JsonValue::Number(*n.value() as f64),
        Value::Float(f) => JsonValue::Number(*f.value()),
        Value::Boolean(b) => JsonValue::Bool(*b.value()),
        Value::Datetime(d) => JsonValue::String(d.value().to_string()),
        Value::Array(a) => JsonValue::Array(a.iter().map(value_to_json).collect()),
        Value::InlineTable(t) => JsonValue::Object(
            t.iter()
                .map(|(k, v)| (k.to_owned(), value_to_json(v)))
                .collect(),
        ),
    }
}

fn fill(t: &mut Table, entries: &[(String, JsonValue)]) {
    for (k, v) in entries {
        if let Some(item) = json_to_item(v) {
            t.insert(k, item);
        }
    }
}

fn json_to_item(v: &JsonValue) -> Option<Item> {
    match v {
        JsonValue::Null => None,
        JsonValue::Object(entries) => {
            let mut t = Table::new();
            fill(&mut t, entries);
            Some(Item::Table(t))
        }
        JsonValue::Array(items)
            if !items.is_empty() && items.iter().all(|i| matches!(i, JsonValue::Object(_))) =>
        {
            let mut a = ArrayOfTables::new();
            for i in items {
                if let JsonValue::Object(entries) = i {
                    let mut t = Table::new();
                    fill(&mut t, entries);
                    a.push(t);
                }
            }
            Some(Item::ArrayOfTables(a))
        }
        other => Some(Item::Value(json_to_value(other))),
    }
}

fn json_to_value(v: &JsonValue) -> Value {
    match v {
        JsonValue::Null => Value::from(""),
        JsonValue::Bool(b) => Value::from(*b),
        JsonValue::Number(n) if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 => {
            Value::from(*n as i64)
        }
        JsonValue::Number(n) => Value::from(*n),
        JsonValue::String(s) => Value::from(s.as_str()),
        JsonValue::Array(items) => Value::Array(items.iter().map(json_to_value).collect::<Array>()),
        JsonValue::Object(entries) => {
            let mut t = InlineTable::new();
            for (k, v) in entries {
                if !matches!(v, JsonValue::Null) {
                    t.insert(k, json_to_value(v));
                }
            }
            Value::InlineTable(t)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_scalars_tables_and_table_arrays() {
        let src = JsonValue::Object(vec![
            ("data_dir".into(), "~/d".into()),
            ("listen_port".into(), 8080_i64.into()),
            ("mmr_lambda".into(), 0.7_f64.into()),
            ("graph_enabled".into(), true.into()),
            (
                "signal_words".into(),
                JsonValue::Array(vec!["a".into(), "b".into()]),
            ),
            (
                "namespaces".into(),
                JsonValue::Array(vec![JsonValue::Object(vec![(
                    "name".into(),
                    "work".into(),
                )])]),
            ),
            (
                "agent_overrides".into(),
                JsonValue::Object(vec![(
                    "x".into(),
                    JsonValue::Object(vec![("k".into(), 1_i64.into())]),
                )]),
            ),
        ]);
        let text = to_string(&src);
        assert_eq!(parse(&text).as_ref(), Ok(&src), "{text}");
    }

    #[test]
    fn refuses_malformed_toml() {
        assert!(parse("a = ").is_err());
    }
}
